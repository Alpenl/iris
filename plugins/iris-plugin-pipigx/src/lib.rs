//! Pipi Gaoxiao share-link resolver and minimal media browser for Iris.
mod crypto;
mod feed;
mod parser;

use std::collections::BTreeMap;

use iris_plugin_sdk::{
    api::{
        RemoteResource, SourceEntryKind, SourceErrorKind,
        v2::{
            ErrorCode, Generation, HostCommand, HostEvent, Id,
            source::{BreadcrumbItem, MediaDetails, SourceEntry, SourcePage},
            task::Task,
            task_result::{HttpResult, ReadResult},
        },
    },
    client::{Host, completed},
    serde_json::Value,
    source::{StreamBuilder, source_error},
};

const SOURCE_ID: &str = "share";
const SHARE_API_URL: &str = "https://h5.pipigx.com/ppapi/share/fetch_content";
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const READ_CHUNK_BYTES: u32 = 256 * 1024;
const USER_AGENT: &str = "Mozilla/5.0 (Linux; Android 14; K) AppleWebKit/537.36 Chrome/132.0.0.0 Mobile Safari/537.36";

#[derive(Default)]
pub struct Plugin {
    windows: BTreeMap<Id, WindowState>,
}

#[derive(Default)]
struct WindowState {
    generation: Generation,
    pending: BTreeMap<Id, PendingRequest>,
    crypto: Option<crypto::CryptoSession>,
    guest: Option<feed::GuestIdentity>,
    feed_session_id: Option<String>,
    feed_media: BTreeMap<String, feed::FeedMedia>,
}

struct PendingRequest {
    request_id: Id,
    kind: PendingKind,
    stream: Option<Id>,
    body: Vec<u8>,
    response_headers: Vec<(String, String)>,
}

enum PendingKind {
    GuestRegister {
        identity: feed::PendingIdentity,
        direction: String,
        next_cursor: String,
    },
    RecommendFeed {
        next_cursor: String,
    },
    Resolve {
        referer: String,
        post_id: String,
        media_id: Option<String>,
    },
    BrowseShare {
        referer: String,
        post_id: String,
        mid: Option<String>,
    },
}

impl Plugin {
    pub fn on_event<H: Host>(
        &mut self,
        host: &mut H,
        event: HostEvent<Value>,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        match event {
            HostEvent::WindowClosed { window } => {
                self.windows.remove(&window);
                Ok(Vec::new())
            }
            HostEvent::Shutdown => {
                self.windows.clear();
                Ok(Vec::new())
            }
            HostEvent::Window { window, generation, body } => {
                let state = self.windows.entry(window).or_default();
                if state.generation != generation {
                    state.pending.clear();
                    state.generation = generation;
                }
                match *body {
                    HostEvent::ResolveUrl { request_id, url } => {
                        Self::begin_resolve(host, state, request_id, url)
                    }
                    HostEvent::SourceBrowse {
                        request_id, source_id, folder_id, query, page, ..
                    } => {
                        if source_id == feed::SOURCE_ID {
                            if folder_id.is_some() {
                                return Ok(vec![source_error(
                                    request_id,
                                    "推荐内容没有子目录",
                                    SourceErrorKind::Config,
                                    None,
                                )]);
                            }
                            match feed::recommend_page_request(page.as_deref()) {
                                Ok((direction, next_cursor)) => {
                                    Self::begin_feed_browse(host, state, request_id, direction, next_cursor)
                                }
                                Err(message) => Ok(vec![source_error(
                                    request_id,
                                    message,
                                    SourceErrorKind::Config,
                                    None,
                                )]),
                            }
                        } else if source_id != SOURCE_ID {
                            Ok(vec![source_error(
                                request_id,
                                "未知的皮皮搞笑播放源",
                                SourceErrorKind::Config,
                                None,
                            )])
                        } else if folder_id.is_some() {
                            Ok(vec![source_error(
                                request_id,
                                "请返回分享入口并粘贴皮皮搞笑分享链接",
                                SourceErrorKind::Config,
                                None,
                            )])
                        } else if let Some(share_url) = query
                            .map(|value| value.trim().to_owned())
                            .filter(|value| !value.is_empty())
                        {
                            Self::begin_share_browse(host, state, request_id, share_url)
                        } else {
                            Ok(vec![HostCommand::ProvideSourcePage {
                                request_id,
                                page: Box::new(build_prompt_page()),
                            }])
                        }
                    }
                    HostEvent::SourceResolve { request_id, entry_id, .. } => {
                        if let Some(media) = state.feed_media.get(&entry_id).cloned() {
                            let kind = match media.kind {
                                parser::MediaKind::Video => SourceEntryKind::Video,
                                parser::MediaKind::Image => SourceEntryKind::Photo,
                            };
                            let resource = RemoteResource {
                                url: media.url.clone(),
                                headers: vec![
                                    ("User-Agent".into(), USER_AGENT.into()),
                                    ("Referer".into(), media.referer.clone()),
                                ],
                                origin_grant: None,
                            };
                            let cover = media.cover.as_ref().map(|url| RemoteResource {
                                url: url.clone(),
                                headers: vec![("Referer".into(), media.referer.clone())],
                                origin_grant: None,
                            });
                            Ok(vec![StreamBuilder::direct_http(resource)
                                .title(media.title)
                                .kind(kind)
                                .details(MediaDetails {
                                    creator: media.author,
                                    cover,
                                    ..MediaDetails::default()
                                })
                                .into_command(request_id)])
                        } else {
                            let Some(rest) = entry_id.strip_prefix("asset:") else {
                                return Ok(vec![source_error(
                                    request_id,
                                    "不支持的皮皮搞笑媒体条目",
                                    SourceErrorKind::Config,
                                    None,
                                )]);
                            };
                            let parts: Vec<_> = rest.split(':').collect();
                            if parts.len() < 4
                                || parts[0].is_empty()
                                || !parts[0].bytes().all(|b| b.is_ascii_digit())
                                || !parts[2].bytes().all(|b| b.is_ascii_digit())
                            {
                                Ok(vec![source_error(
                                    request_id,
                                    "媒体条目 ID 无效",
                                    SourceErrorKind::Config,
                                    None,
                                )])
                            } else {
                                let post_id = parts[0];
                                let mid = parts[1];
                                let media_id = parts[2];
                                let referer = canonical_referer(post_id, mid);
                                Self::begin_resolve_selected(
                                    host,
                                    state,
                                    request_id,
                                    referer,
                                    Some(media_id.to_owned()),
                                )
                            }
                        }
                    }
                    HostEvent::Completed { operation_id, result, .. } => {
                        Self::complete(host, state, operation_id, result)
                    }
                    _ => Ok(Vec::new()),
                }
            }
            _ => Ok(Vec::new()),
        }
    }

    fn begin_resolve<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        referer: String,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        Self::begin_resolve_selected(host, state, request_id, referer, None)
    }

    fn begin_resolve_selected<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        referer: String,
        media_id: Option<String>,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let referer = match parser::normalize_share_url(&referer) {
            Ok(value) => value,
            Err(message) => {
                return Ok(vec![source_error(
                    request_id,
                    message,
                    SourceErrorKind::Config,
                    None,
                )]);
            }
        };
        let (post_id, _) = match parser::extract_post_identity(&referer) {
            Ok(value) => value,
            Err(message) => {
                return Ok(vec![source_error(
                    request_id,
                    message,
                    SourceErrorKind::Config,
                    None,
                )]);
            }
        };
        let body = share_request_body(&post_id, &referer);
        Self::begin_http(
            host,
            state,
            request_id,
            SHARE_API_URL,
            "https://h5.pipigx.com".to_owned(),
            referer.clone(),
            body,
            PendingKind::Resolve { post_id, referer, media_id },
        )
    }

    fn begin_share_browse<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        referer: String,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let referer = match parser::normalize_share_url(&referer) {
            Ok(value) => value,
            Err(_) => {
                // This source does not require login, so Iris does not render auth_hint.
                // Return the guidance in the visible breadcrumb instead of an empty/error page.
                return Ok(vec![HostCommand::ProvideSourcePage {
                    request_id,
                    page: Box::new(build_prompt_page_with_hint(
                        "暂不支持关键词搜索。请粘贴完整的皮皮搞笑视频或图集分享链接，再按 Enter。",
                    )),
                }]);
            }
        };
        let (post_id, mid) = match parser::extract_post_identity(&referer) {
            Ok(value) => value,
            Err(_) => {
                return Ok(vec![HostCommand::ProvideSourcePage {
                    request_id,
                    page: Box::new(build_prompt_page_with_hint(
                        "分享链接格式不正确。请粘贴完整的皮皮搞笑视频或图集分享链接。",
                    )),
                }]);
            }
        };
        let body = share_request_body(&post_id, &referer);
        Self::begin_http(
            host,
            state,
            request_id,
            SHARE_API_URL,
            "https://h5.pipigx.com".to_owned(),
            referer.clone(),
            body,
            PendingKind::BrowseShare { referer, post_id, mid },
        )
    }

    fn begin_feed_browse<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        direction: &str,
        next_cursor: String,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        if state.crypto.is_none() {
            match crypto::CryptoSession::new(host) {
                Ok(session) => state.crypto = Some(session),
                Err(error) => {
                    return Ok(vec![source_error(
                        request_id,
                        format!("初始化皮皮搞笑加密会话失败：{error:?}"),
                        SourceErrorKind::Network,
                        None,
                    )]);
                }
            }
        }
        if state.guest.is_none() {
            let identity = match feed::random_uuid_and_did(host) {
                Ok(identity) => identity,
                Err(error) => {
                    return Ok(vec![source_error(
                        request_id,
                        format!("创建皮皮搞笑游客身份失败：{error:?}"),
                        SourceErrorKind::Network,
                        None,
                    )]);
                }
            };
            let timestamp = match feed::timestamp_ms(host) {
                Ok(timestamp) => timestamp,
                Err(error) => {
                    return Ok(vec![source_error(
                        request_id,
                        format!("读取 Iris 系统时间失败：{error:?}"),
                        SourceErrorKind::Network,
                        None,
                    )]);
                }
            };
            let body = feed::guest_request_body(&identity, timestamp);
            return Self::begin_encrypted_http(
                host,
                state,
                request_id,
                &format!("{}/account/register_guest", feed::API_BASE),
                body,
                PendingKind::GuestRegister {
                    identity,
                    direction: direction.to_owned(),
                    next_cursor,
                },
                0,
            );
        }
        Self::begin_recommend_feed(host, state, request_id, direction, next_cursor)
    }

    fn begin_recommend_feed<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        direction: &str,
        next_cursor: String,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        if state.crypto.is_none() {
            match crypto::CryptoSession::new(host) {
                Ok(session) => state.crypto = Some(session),
                Err(error) => {
                    return Ok(vec![source_error(
                        request_id,
                        format!("初始化皮皮搞笑加密会话失败：{error:?}"),
                        SourceErrorKind::Network,
                        None,
                    )]);
                }
            }
        }
        if state.feed_session_id.is_none() {
            match feed::random_session_id(host) {
                Ok(session_id) => state.feed_session_id = Some(session_id),
                Err(error) => {
                    return Ok(vec![source_error(
                        request_id,
                        format!("创建推荐流会话失败：{error:?}"),
                        SourceErrorKind::Network,
                        None,
                    )]);
                }
            }
        }
        let Some(guest) = state.guest.as_ref().cloned() else {
            return Ok(vec![source_error(
                request_id,
                "皮皮搞笑游客会话尚未建立，请重新打开推荐源",
                SourceErrorKind::Network,
                None,
            )]);
        };
        let session_id = state.feed_session_id.as_deref().ok_or(ErrorCode::BadState)?;
        let timestamp = match feed::timestamp_ms(host) {
            Ok(timestamp) => timestamp,
            Err(error) => {
                return Ok(vec![source_error(
                    request_id,
                    format!("读取 Iris 系统时间失败：{error:?}"),
                    SourceErrorKind::Network,
                    None,
                )]);
            }
        };
        let body = feed::recommend_request_body(
            &guest,
            session_id,
            direction,
            timestamp,
        );
        Self::begin_encrypted_http(
            host,
            state,
            request_id,
            &format!("{}/index/recommend", feed::API_BASE),
            body,
            PendingKind::RecommendFeed { next_cursor },
            guest.mid,
        )
    }

    fn begin_encrypted_http<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        url: &str,
        body: String,
        kind: PendingKind,
        mid: u64,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let encrypted = match state
            .crypto
            .as_ref()
            .ok_or(ErrorCode::BadState)?
            .encode_request(host, body.as_bytes())
        {
            Ok(encrypted) => encrypted,
            Err(error) => {
                return Ok(vec![source_error(
                    request_id,
                    format!("准备皮皮搞笑加密请求失败：{error:?}"),
                    SourceErrorKind::Network,
                    None,
                )]);
            }
        };
        let signature = state
            .crypto
            .as_ref()
            .ok_or(ErrorCode::BadState)?
            .sign_request(url, &encrypted);
        let protocol = state
            .crypto
            .as_ref()
            .ok_or(ErrorCode::BadState)?
            .protocol_header(host)?
            .to_owned();
        let body_blob = match host.blob(&encrypted) {
            Ok(blob) => blob,
            Err(error) => {
                return Ok(vec![source_error(
                    request_id,
                    format!("创建皮皮搞笑请求数据失败：{error:?}"),
                    SourceErrorKind::Network,
                    None,
                )]);
            }
        };
        let submit = host.submit(&Task::HttpStart {
            method: "POST".into(),
            url: format!("{url}?sign={signature}"),
            headers: vec![
                ("Content-Type".into(), "application/xcp".into()),
                ("Request-Type".into(), "text/json".into()),
                ("X-Xc-Proto-Req".into(), protocol),
                ("X-Xc-Agent".into(), "av=2.99.425,dt=0".into()),
                ("ZYP".into(), format!("mid={mid}")),
                ("User-Agent".into(), feed::USER_AGENT.into()),
                ("Accept".into(), "application/json, text/plain, */*".into()),
                ("Accept-Encoding".into(), "identity".into()),
            ],
            body_handle: Some(body_blob),
            stream_body: false,
            follow_redirects: true,
            timeout_ms: Some(30_000),
            origin_grant: None,
        });
        host.close(body_blob);
        let operation_id = match submit {
            Ok(operation_id) => operation_id,
            Err(error) => {
                return Ok(vec![source_error(
                    request_id,
                    format!("Iris 拒绝提交皮皮搞笑请求：{error:?}"),
                    SourceErrorKind::Network,
                    None,
                )]);
            }
        };
        state.pending.insert(operation_id, PendingRequest {
            request_id,
            kind,
            stream: None,
            body: Vec::new(),
            response_headers: Vec::new(),
        });
        Ok(Vec::new())
    }

    fn begin_http<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        url: &str,
        origin: String,
        referer: String,
        body: String,
        kind: PendingKind,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let body_blob = match host.blob(body.as_bytes()) {
            Ok(blob) => blob,
            Err(error) => {
                return Ok(vec![source_error(
                    request_id,
                    format!("创建皮皮搞笑分享请求数据失败：{error:?}"),
                    SourceErrorKind::Network,
                    None,
                )]);
            }
        };
        let submit = host.submit(&Task::HttpStart {
            method: "POST".into(),
            url: url.into(),
            headers: vec![
                ("Content-Type".into(), "application/json;charset=utf-8".into()),
                ("Accept".into(), "application/json".into()),
                ("Origin".into(), origin),
                ("Referer".into(), referer),
                ("User-Agent".into(), "Mozilla/5.0 (Linux; Android 14; K) AppleWebKit/537.36 Chrome/132.0.0.0 Mobile Safari/537.36".into()),
            ],
            body_handle: Some(body_blob),
            stream_body: false,
            follow_redirects: true,
            timeout_ms: Some(20_000),
            origin_grant: None,
        });
        host.close(body_blob);
        let operation_id = match submit {
            Ok(operation_id) => operation_id,
            Err(error) => {
                return Ok(vec![source_error(
                    request_id,
                    format!("Iris 拒绝提交皮皮搞笑请求：{error:?}"),
                    SourceErrorKind::Network,
                    None,
                )]);
            }
        };
        state.pending.insert(operation_id, PendingRequest {
            request_id,
            kind,
            stream: None,
            body: Vec::new(),
            response_headers: Vec::new(),
        });
        Ok(Vec::new())
    }

    fn complete<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        operation_id: Id,
        result: Value,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let Some(mut pending) = state.pending.remove(&operation_id) else {
            return Ok(Vec::new());
        };

        if pending.stream.is_none() {
            match completed::<HttpResult>(result) {
                Ok(HttpResult::Response { stream_handle, status, headers, .. }) => {
                    pending.response_headers = headers;
                    if !(200..300).contains(&status) {
                        host.close(stream_handle);
                        return Ok(vec![source_error(
                            pending.request_id,
                            format!("皮皮搞笑接口返回 HTTP {status}"),
                            SourceErrorKind::Network,
                            None,
                        )]);
                    }
                    match host.submit(&Task::HttpRead {
                        handle: stream_handle,
                        len: READ_CHUNK_BYTES,
                    }) {
                        Ok(read_op) => {
                            pending.stream = Some(stream_handle);
                            state.pending.insert(read_op, pending);
                            Ok(Vec::new())
                        }
                        Err(error) => {
                            host.close(stream_handle);
                            Ok(vec![source_error(
                                pending.request_id,
                                format!("启动皮皮搞笑响应读取失败：{error:?}"),
                                SourceErrorKind::Network,
                                None,
                            )])
                        }
                    }
                }
                Ok(HttpResult::Upload { stream_handle, .. }) => {
                    host.close(stream_handle);
                    Ok(vec![source_error(
                        pending.request_id,
                        "皮皮搞笑接口没有返回响应",
                        SourceErrorKind::Network,
                        None,
                    )])
                }
                Err(error) => Ok(vec![source_error(
                    pending.request_id,
                    format!("读取皮皮搞笑接口响应失败：{error}"),
                    SourceErrorKind::Network,
                    None,
                )]),
            }
        } else {
            match completed::<ReadResult>(result) {
                Ok(read) => {
                    let chunk = match host.take_blob(read.blob) {
                        Ok(chunk) => chunk,
                        Err(error) => {
                            if let Some(stream) = pending.stream.take() {
                                host.close(stream);
                            }
                            return Ok(vec![source_error(
                                pending.request_id,
                                format!("读取皮皮搞笑响应数据失败：{error:?}"),
                                SourceErrorKind::Network,
                                None,
                            )]);
                        }
                    };
                    if pending.body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                        if let Some(stream) = pending.stream.take() {
                            host.close(stream);
                        }
                        return Ok(vec![source_error(
                            pending.request_id,
                            "皮皮搞笑返回内容过大，已停止读取",
                            SourceErrorKind::Network,
                            None,
                        )]);
                    }
                    pending.body.extend_from_slice(&chunk);
                    if read.eof {
                        if let Some(stream) = pending.stream.take() {
                            host.close(stream);
                        }
                        return Self::finish_response(host, state, pending);
                    }
                    let stream = pending.stream.ok_or(ErrorCode::StaleHandle)?;
                    match host.submit(&Task::HttpRead { handle: stream, len: READ_CHUNK_BYTES }) {
                        Ok(next_op) => {
                            state.pending.insert(next_op, pending);
                            Ok(Vec::new())
                        }
                        Err(error) => {
                            host.close(stream);
                            Ok(vec![source_error(
                                pending.request_id,
                                format!("继续读取皮皮搞笑响应失败：{error:?}"),
                                SourceErrorKind::Network,
                                None,
                            )])
                        }
                    }
                }
                Err(error) => {
                    if let Some(stream) = pending.stream.take() {
                        host.close(stream);
                    }
                    Ok(vec![source_error(
                        pending.request_id,
                        format!("读取帖子数据失败：{error}"),
                        SourceErrorKind::Network,
                        None,
                    )])
                }
            }
        }
    }

    fn finish_response<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        pending: PendingRequest,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let encrypted = matches!(
            &pending.kind,
            PendingKind::GuestRegister { .. } | PendingKind::RecommendFeed { .. }
        );
        let response_bytes = if encrypted {
            let content_type =
                response_header(&pending.response_headers, "content-type").unwrap_or("");
            let gzip = content_type.to_ascii_lowercase().contains("application/xcp");
            let response_protocol =
                response_header(&pending.response_headers, "x-xc-proto-res");
            match state
                .crypto
                .as_mut()
                .ok_or(ErrorCode::BadState)?
                .decode_api_response(host, &pending.body, response_protocol, gzip)
            {
                Ok(bytes) => bytes,
                Err(error) => {
                    return Ok(vec![source_error(
                        pending.request_id,
                        format!("解密皮皮搞笑响应失败：{error}"),
                        SourceErrorKind::Network,
                        None,
                    )]);
                }
            }
        } else {
            pending.body.clone()
        };

        let value: Value = match iris_plugin_sdk::serde_json::from_slice(&response_bytes) {
            Ok(value) => value,
            Err(_) => {
                return Ok(vec![source_error(
                    pending.request_id,
                    "皮皮搞笑返回了无法识别的数据",
                    SourceErrorKind::Network,
                    None,
                )]);
            }
        };

        match pending.kind {
            PendingKind::GuestRegister { identity, direction, next_cursor } => {
                let guest = match feed::parse_guest_response(&value, identity) {
                    Ok(guest) => guest,
                    Err(message) => {
                        return Ok(vec![source_error(
                            pending.request_id,
                            message,
                            SourceErrorKind::Network,
                            None,
                        )]);
                    }
                };
                state.guest = Some(guest);
                Self::begin_recommend_feed(host, state, pending.request_id, &direction, next_cursor)
            }
            PendingKind::RecommendFeed { next_cursor } => {
                let posts = match parser::parse_recommend_response(&value) {
                    Ok(posts) => posts,
                    Err(message) => {
                        return Ok(vec![source_error(
                            pending.request_id,
                            message,
                            SourceErrorKind::NotFound,
                            None,
                        )]);
                    }
                };
                let (page, cached) = feed::build_feed_page(posts, next_cursor);
                for (entry_id, media) in cached {
                    state.feed_media.insert(entry_id, media);
                }
                // Keep the recent pages playable without allowing an unbounded cache.
                while state.feed_media.len() > 512 {
                    let Some(oldest) = state.feed_media.keys().next().cloned() else {
                        break;
                    };
                    state.feed_media.remove(&oldest);
                }
                Ok(vec![HostCommand::ProvideSourcePage {
                    request_id: pending.request_id,
                    page: Box::new(page),
                }])
            }
            PendingKind::Resolve { referer, post_id, media_id } => {
                let post = match parser::parse_share_response(&value, &post_id) {
                    Ok(post) => post,
                    Err(message) => {
                        return Ok(vec![source_error(
                            pending.request_id,
                            message,
                            SourceErrorKind::NotFound,
                            None,
                        )]);
                    }
                };
                let Some(item) = select_media(&post, media_id.as_deref()) else {
                    return Ok(vec![source_error(
                        pending.request_id,
                        "帖子中没有可用的视频或图片",
                        SourceErrorKind::NotFound,
                        None,
                    )]);
                };
                let kind = match item.kind {
                    parser::MediaKind::Video => SourceEntryKind::Video,
                    parser::MediaKind::Image => SourceEntryKind::Photo,
                };
                let resource = RemoteResource {
                    url: item.url.clone(),
                    headers: vec![
                        ("User-Agent".into(), USER_AGENT.into()),
                        ("Referer".into(), referer),
                    ],
                    origin_grant: None,
                };
                let cover = item.cover.as_ref().map(|url| RemoteResource {
                    url: url.clone(),
                    headers: Vec::new(),
                    origin_grant: None,
                });
                let details = MediaDetails {
                    creator: post.author,
                    cover,
                    ..MediaDetails::default()
                };
                let title = if post.text.is_empty() {
                    parser::sanitize_source_text(&post.title, 1024, true)
                } else {
                    parser::sanitize_source_text(&post.text, 1024, true)
                };
                Ok(vec![StreamBuilder::direct_http(resource)
                    .title(title)
                    .kind(kind)
                    .details(details)
                    .into_command(pending.request_id)])
            }
            PendingKind::BrowseShare { referer, post_id, mid } => {
                let post = match parser::parse_share_response(&value, &post_id) {
                    Ok(post) => post,
                    Err(message) => {
                        return Ok(vec![source_error(
                            pending.request_id,
                            message,
                            SourceErrorKind::NotFound,
                            None,
                        )]);
                    }
                };
                let page = build_share_page(&post, &post_id, mid.as_deref(), &referer);
                Ok(vec![HostCommand::ProvideSourcePage {
                    request_id: pending.request_id,
                    page: Box::new(page),
                }])
            }
        }
    }
}


fn response_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn select_media<'a>(
    post: &'a parser::ParsedPost,
    media_id: Option<&str>,
) -> Option<&'a parser::MediaItem> {
    match media_id {
        Some(id) => post.media.iter().find(|item| item.id == id),
        None => post.media.first(),
    }
}

fn share_request_body(post_id: &str, referer: &str) -> String {
    let mid = parser::extract_post_identity(referer)
        .ok()
        .and_then(|(_, mid)| mid)
        .map_or("null".to_owned(), |value| value);
    format!(r#"{{"mid":{mid},"pid":{post_id},"type":"post"}}"#)
}

fn canonical_referer(post_id: &str, mid: &str) -> String {
    if !mid.is_empty() && mid.bytes().all(|b| b.is_ascii_digit()) {
        format!("https://h5.ippzone.com/pp/post/{post_id}?pid={post_id}&mid={mid}&type=post")
    } else {
        format!("https://h5.ippzone.com/pp/post/{post_id}?pid={post_id}&type=post")
    }
}

fn build_prompt_page() -> SourcePage {
    build_prompt_page_with_hint(
        "请在列表上方打开筛选框，粘贴完整的皮皮搞笑分享链接并按 Enter。支持视频、单图和多图图集。",
    )
}

fn build_prompt_page_with_hint(hint: &str) -> SourcePage {
    SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: SOURCE_ID.to_owned(),
        folder_id: None,
        parent_id: None,
        title: "皮皮搞笑分享播放".to_owned(),
        entries: Vec::new(),
        next_page: None,
        // This source is public and needs no login. Iris only renders auth_hint
        // inside its login card, so put the usage instruction in a visible breadcrumb.
        authenticated: true,
        auth_hint: None,
        filters: Vec::new(),
        breadcrumbs: vec![BreadcrumbItem {
            folder_id: None,
            label: hint.to_owned(),
        }],
    }
}

fn build_share_page(
    post: &parser::ParsedPost,
    post_id: &str,
    mid: Option<&str>,
    referer: &str,
) -> SourcePage {
    let description = parser::sanitize_source_text(&post.text, 512, false);
    let author = post.author.as_deref()
        .map(|value| parser::sanitize_source_text(value, 512, true))
        .filter(|value| !value.is_empty());
    let page_title = if description.is_empty() {
        parser::sanitize_source_text(&post.title, 1024, false)
    } else {
        parser::sanitize_source_text(&post.text, 1024, false)
    };
    let mut entries = Vec::with_capacity(post.media.len());
    for (index, media) in post.media.iter().enumerate() {
        let (kind, name, badge) = match media.kind {
            parser::MediaKind::Video => (
                SourceEntryKind::Video,
                if post.media.iter().filter(|item| item.kind == parser::MediaKind::Video).count() > 1 {
                    format!("视频 {}", index + 1)
                } else {
                    "视频".to_owned()
                },
                "视频",
            ),
            parser::MediaKind::Image => (
                SourceEntryKind::Photo,
                format!("图片 {}", index + 1),
                "图片",
            ),
        };
        let thumb = media.cover.as_deref().unwrap_or(&media.url);
        entries.push(SourceEntry {
            playback_id: None,
            details: None,
            id: format!("asset:{post_id}:{}:{}:{index}", mid.unwrap_or(""), media.id),
            name,
            kind,
            size: None,
            modified_secs: None,
            duration: None,
            subtitle: author.clone(),
            variants: Vec::new(),
            thumbnail: Some(RemoteResource {
                url: thumb.to_owned(),
                headers: vec![("Referer".into(), referer.to_owned())],
                origin_grant: None,
            }),
            badge: Some(badge.to_owned()),
            description: (!description.is_empty()).then(|| description.clone()),
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        });
    }
    SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: SOURCE_ID.to_owned(),
        folder_id: None,
        parent_id: None,
        title: page_title,
        entries,
        next_page: None,
        authenticated: false,
        auth_hint: Some("选择视频或图片即可交给 Iris 原生播放器；多图帖子会逐张列出。".to_owned()),
        filters: Vec::new(),
        breadcrumbs: Vec::new(),
    }
}

iris_plugin_sdk::export_typed_plugin!(Plugin, |plugin, event| {
    let mut host = iris_plugin_sdk::client::WasmHost;
    plugin.on_event(&mut host, event)
});

#[cfg(test)]
mod tests {
    use super::{build_prompt_page, build_prompt_page_with_hint, build_share_page, canonical_referer, share_request_body};
    use crate::parser::{MediaItem, MediaKind, ParsedPost};
    use iris_plugin_sdk::{api::SourceEntryKind, serde_json::{self, Value}};
    

    #[test]
    fn browse_guest_and_recommend_events_roundtrip_through_the_typed_reply_codec() {
        use iris_plugin_sdk::{
            api::v2::{Generation, HostCommand, HostEvent, Id, Reply, Role, MESSAGE_LIMIT, task::Task},
            json::{decode, encode},
            testing::{MockHost, init_event},
        };
        use iris_plugin_sdk::serde_json::json;

        fn scoped(window: u64, generation: Generation, body: HostEvent<iris_plugin_sdk::serde_json::Value>)
            -> HostEvent<iris_plugin_sdk::serde_json::Value>
        {
            HostEvent::Window {
                window: Id(window),
                generation,
                body: Box::new(body),
            }
        }


        // Exercise the SDK's real event JSON decoder before plugin dispatch.
        fn dispatch_event(
            plugin: &mut super::Plugin,
            host: &mut MockHost,
            event: HostEvent<iris_plugin_sdk::serde_json::Value>,
        ) -> Vec<HostCommand> {
            let input = encode(&event, MESSAGE_LIMIT).unwrap();
            let decoded: HostEvent<iris_plugin_sdk::serde_json::Value> =
                decode(&input, MESSAGE_LIMIT).unwrap();
            plugin.on_event(host, decoded).unwrap()
        }

        fn complete_response(
            plugin: &mut super::Plugin,
            host: &mut MockHost,
            window: u64,
            generation: Generation,
            request_op: Id,
            stream_handle: Id,
            blob_id: Id,
            body: &[u8],
        ) -> Vec<HostCommand> {
            let response = HostEvent::Completed {
                operation_id: request_op,
                generation,
                result: json!({ "ok": {
                    "state": "response",
                    "stream_handle": stream_handle.0.to_string(),
                    "status": 200,
                    "url": "https://h5.ippzone.com/index/recommend",
                    "headers": [],
                    "written": null
                }}),
            };
            let commands = dispatch_event(plugin, host, scoped(window, generation, response));
            assert!(commands.is_empty());

            let (read_op, read_task) = host.pop();
            assert!(matches!(read_task, Task::HttpRead { handle, .. } if handle == stream_handle));
            host.insert_blob(blob_id, body.to_vec());
            let read = HostEvent::Completed {
                operation_id: read_op,
                generation,
                result: json!({ "ok": {
                    "eof": true,
                    "text": false,
                    "blob": blob_id.0.to_string()
                }}),
            };
            dispatch_event(plugin, host, scoped(window, generation, read))
        }

        let mut plugin = super::Plugin::default();
        let mut host = MockHost::with_random_fill(7);
        let window = 42;
        let generation = Generation::default();
        let init = init_event(Role::Control);
        assert!(dispatch_event(&mut plugin, &mut host, init).is_empty());

        let browse = HostEvent::SourceBrowse {
            request_id: Id(100),
            source_id: "recommend".into(),
            folder_id: None,
            page: None,
            query: None,
            filters: Default::default(),
        };
        let commands = dispatch_event(&mut plugin, &mut host, scoped(window, generation, browse));
        assert!(commands.is_empty());
        let (guest_op, guest_task) = host.pop();
        assert!(matches!(guest_task, Task::HttpStart { method, .. } if method == "POST"));

        let guest_json = r#"{"ret":1,"mid":123456,"token":"guest-token","pw":"guest-pw"}"#.as_bytes();
        let commands = complete_response(
            &mut plugin,
            &mut host,
            window,
            generation,
            guest_op,
            Id(501),
            Id(601),
            guest_json,
        );
        assert!(commands.is_empty());

        let (feed_op, feed_task) = host.pop();
        assert!(matches!(feed_task, Task::HttpStart { method, .. } if method == "POST"));
        let feed_json = r#"{"ret":1,"data":{"list":[
            {"id":123,"content":"测试视频","member":{"name":"皮友"},
             "imgs":[{"id":9001,"video":1}],
             "videos":{"9001":{"url":"https://video03.szsttkj.com/video/test.mp4"}}},
            {"id":124,"content":"测试图片","member":{"name":"皮友B"},
             "imgs":[{"id":9002,"video":0,
               "url":"https://file.ippzone.com/img/view/id/9002.jpg"}]}
        ]}}"#.as_bytes();
        let commands = complete_response(
            &mut plugin,
            &mut host,
            window,
            generation,
            feed_op,
            Id(502),
            Id(602),
            feed_json,
        );
        assert_eq!(commands.len(), 1);
        assert!(matches!(&commands[0], HostCommand::ProvideSourcePage { page, .. }
            if page.entries.len() == 2));

        // Exercise the same Reply<HostCommand> JSON boundary used by iris_on_event.
        let bytes = encode(&Reply::Ok { ok: commands }, 64 * 1024).unwrap();
        let decoded: Reply<HostCommand> = iris_base::bounded_json::decode_exact(&bytes, 64 * 1024).unwrap();
        assert!(matches!(decoded, Reply::Ok { ok }
            if matches!(ok.as_slice(), [HostCommand::ProvideSourcePage { page, .. }] if page.entries.len() == 2)));
    }

    #[test]
    fn builds_share_request_for_posts_with_or_without_member_id() {
        let referer = "https://h5.ippzone.com/spacey/post/123?pid=123&mid=42";
        let body = share_request_body("123", referer);
        let value: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["pid"], 123);
        assert_eq!(value["mid"], 42);
        assert_eq!(value["type"], "post");
        
        let referer = "https://h5.ippzone.com/pp/post/123?pid=123";
        let body = share_request_body("123", referer);
        let value: Value = serde_json::from_str(&body).unwrap();
        assert!(value["mid"].is_null());
    }

    #[test]
    fn builds_an_empty_landing_page_with_visible_usage_guidance() {
        let page = build_prompt_page();
        assert_eq!(page.source_id, "share");
        assert!(page.entries.is_empty());
        assert_eq!(page.title, "皮皮搞笑分享播放");
        assert!(page.auth_hint.is_none());
        assert!(
            page.breadcrumbs
                .iter()
                .any(|crumb| crumb.label.contains("按 Enter"))
        );
    }

    #[test]
    fn prompt_page_shows_usage_hint_in_visible_breadcrumbs() {
        let page = build_prompt_page();
        assert!(page.entries.is_empty());
        assert!(page.authenticated);
        assert!(page.auth_hint.is_none());
        assert!(
            page.breadcrumbs
                .iter()
                .any(|crumb| crumb.label.contains("粘贴完整的皮皮搞笑分享链接"))
        );
    }

    #[test]
    fn unsupported_keyword_queries_are_rejected_by_link_parser() {
        for query in ["我", "搞笑视频"] {
            assert!(crate::parser::extract_post_identity(query).is_err());
        }
        let page = build_prompt_page_with_hint(
            "暂不支持关键词搜索。请粘贴完整的皮皮搞笑视频或图集分享链接，再按 Enter。",
        );
        assert!(
            page.breadcrumbs
                .iter()
                .any(|crumb| crumb.label.contains("不支持关键词搜索"))
        );
    }

    #[test]
    fn lists_video_and_every_image_in_a_shared_album() {
        let post = ParsedPost {
            id: "123".to_owned(),
            title: "测试帖子".to_owned(),
            author: Some("皮友".to_owned()),
            text: "测试内容".to_owned(),
            media: vec![
                MediaItem {
                    kind: MediaKind::Video,
                    id: "9001".to_owned(),
                    url: "https://cdn.ippzone.com/video/test.mp4".to_owned(),
                    cover: Some("https://file.ippzone.com/img/frame/id/9001".to_owned()),
                },
                MediaItem {
                    kind: MediaKind::Image,
                    id: "9002".to_owned(),
                    url: "https://file.ippzone.com/img/view/id/9002".to_owned(),
                    cover: None,
                },
                MediaItem {
                    kind: MediaKind::Image,
                    id: "9003".to_owned(),
                    url: "https://file.ippzone.com/img/view/id/9003".to_owned(),
                    cover: None,
                },
            ],
        };
        let page = build_share_page(&post, "123", Some("42"), "https://h5.ippzone.com/pp/post/123?pid=123&mid=42");
        assert_eq!(page.entries.len(), 3);
        assert_eq!(page.entries[0].kind, SourceEntryKind::Video);
        assert_eq!(page.entries[1].kind, SourceEntryKind::Photo);
        assert_eq!(page.entries[2].kind, SourceEntryKind::Photo);
        assert_eq!(page.entries[0].id, "asset:123:42:9001:0");
        assert_eq!(page.entries[2].id, "asset:123:42:9003:2");
    }

    #[test]
    fn selected_media_does_not_fall_back_to_first_item() {
        let post = ParsedPost {
            id: "123".to_owned(),
            title: "测试".to_owned(),
            author: None,
            text: String::new(),
            media: vec![
                MediaItem { kind: MediaKind::Video, id: "1".to_owned(), url: "https://cdn.ippzone.com/1.mp4".to_owned(), cover: None },
                MediaItem { kind: MediaKind::Image, id: "2".to_owned(), url: "https://file.ippzone.com/2.jpg".to_owned(), cover: None },
            ],
        };
        assert_eq!(super::select_media(&post, Some("2")).map(|item| item.id.as_str()), Some("2"));
        assert!(super::select_media(&post, Some("missing")).is_none());
        assert_eq!(super::select_media(&post, None).map(|item| item.id.as_str()), Some("1"));
    }

    #[test]
    fn creates_canonical_referer_for_an_album_item() {
        assert_eq!(
            canonical_referer("123", "42"),
            "https://h5.ippzone.com/pp/post/123?pid=123&mid=42&type=post"
        );
        assert_eq!(
            canonical_referer("123", ""),
            "https://h5.ippzone.com/pp/post/123?pid=123&type=post"
        );
    }
}
