//! Anonymous Pipi Gaoxiao media source and URL resolver for Iris.
mod catalog;
mod comments;
mod parser;

use std::collections::BTreeMap;

use iris_plugin_sdk::{
    api::{
        RemoteResource, SourceEntryKind, SourceErrorKind,
        v2::{
            ErrorCode, Generation, HostCommand, HostEvent, Id,
            source::MediaDetails,
            task::Task,
            task_result::{HttpResult, ReadResult},
        },
    },
    client::{Host, completed},
    serde_json::Value,
    source::{StreamBuilder, source_error},
};

const SHARE_API_URL: &str = "https://h5.pipigx.com/ppapi/share/fetch_content";
const RECOMMEND_API_URL: &str = "https://api.ippzone.com/index/recommend";
const SEARCH_API_URL: &str = "https://api.ippzone.com/search/post";
const COMMENTS_API_URL: &str = "https://api.ippzone.com/review/reviewsV2";
const SUBCOMMENTS_API_URL: &str = "https://api.ippzone.com/review/flat_sub_reviews";
const TOPICS_API_URL: &str = "https://api.ippzone.com/topic/tab_square";
const TOPIC_POSTS_API_URL: &str = "https://api.ippzone.com/topic/posts_list";
const USER_PROFILE_API_URL: &str = "https://api.ippzone.com/user/profile";
const USER_POSTS_API_URL: &str = "https://api.ippzone.com/user/posts";
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const READ_CHUNK_BYTES: u32 = 256 * 1024;

fn feed_session_id(window: Id) -> String {
    // Android uses a process-stable UUID as feed_session_id. Iris exposes a
    // stable numeric window ID; encode it as a UUID-shaped per-window token.
    let value = window.0;
    format!(
        "{:08x}-0000-4000-8000-{:012x}",
        (value >> 32) as u32,
        value & 0x0000_ffff_ffff_ffff
    )
}


#[derive(Default)]
pub struct Plugin {
    windows: BTreeMap<Id, WindowState>,
}

#[derive(Default)]
struct WindowState {
    generation: Generation,
    pending: BTreeMap<Id, PendingRequest>,
    feed_session_id: String,
}

struct PendingRequest {
    request_id: Id,
    kind: PendingKind,
    stream: Option<Id>,
    body: Vec<u8>,
}

enum PendingKind {
    Resolve { referer: String, post_id: String, media_id: Option<String> },
    Recommend { cursor: Option<String> },
    Search { query: String, cursor: Option<String> },
    Comments { post_id: String, folder_id: String, cursor: Option<String> },
    Topics { folder_id: String },
    TopicPosts { topic_id: String, folder_id: String },
    UserProfile { member_id: String, folder_id: String },
    UserPosts { member_id: String, folder_id: String },
    PostPage { post_id: String, folder_id: String },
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
                if state.feed_session_id.is_empty() {
                    state.feed_session_id = feed_session_id(window);
                }
                if state.generation != generation {
                    // Iris revokes operations from the old context generation.
                    state.pending.clear();
                    state.generation = generation;
                }
                match *body {
                    HostEvent::ResolveUrl { request_id, url } => {
                        Self::begin_resolve(host, state, request_id, url)
                    }
                    HostEvent::SourceBrowse {
                        request_id, source_id, folder_id, page, query, ..
                    } => {
                        if source_id != catalog::RECOMMEND_SOURCE_ID {
                            Ok(vec![source_error(request_id, "未知的皮皮搞笑内容源", SourceErrorKind::Config, None)])
                        } else if let Some(folder_id) = folder_id {
                            if folder_id.starts_with("comments:") || folder_id.starts_with("comment:") {
                                Self::begin_comments_page(host, state, request_id, folder_id, page)
                            } else if folder_id == catalog::TOPICS_FOLDER_ID {
                                Self::begin_topics_page(host, state, request_id, folder_id, page)
                            } else if folder_id.starts_with("topic:") {
                                Self::begin_topic_posts_page(host, state, request_id, folder_id, page)
                            } else if folder_id.starts_with("userposts:") {
                                Self::begin_user_posts_page(host, state, request_id, folder_id, page)
                            } else if folder_id.starts_with("user:") {
                                Self::begin_user_profile_page(host, state, request_id, folder_id)
                            } else {
                                Self::begin_post_page(host, state, request_id, folder_id)
                            }
                        } else if let Some(query) = query.map(|q| q.trim().to_owned()).filter(|q| !q.is_empty()) {
                            Self::begin_search_browse(host, state, request_id, query, page)
                        } else {
                            Self::begin_recommend_browse(host, state, request_id, page)
                        }
                    }
                    HostEvent::SourceResolve { request_id, entry_id, .. } => {
                        if let Some(rest) = entry_id.strip_prefix("asset:") {
                            let parts: Vec<_> = rest.split(':').collect();
                            if parts.len() < 4
                                || !parts[0].bytes().all(|b| b.is_ascii_digit())
                                || !parts[2].bytes().all(|b| b.is_ascii_digit())
                            {
                                Ok(vec![source_error(request_id, "帖子媒体条目 ID 无效", SourceErrorKind::Config, None)])
                            } else {
                                let pid = parts[0];
                                let mid = parts[1];
                                let asset_id = parts[2];
                                let referer = if mid.bytes().all(|b| b.is_ascii_digit()) && !mid.is_empty() {
                                    format!("https://h5.ippzone.com/pp/post/{pid}?pid={pid}&mid={mid}&type=post")
                                } else {
                                    format!("https://h5.ippzone.com/pp/post/{pid}?pid={pid}&type=post")
                                };
                                Self::begin_resolve_selected(host, state, request_id, referer, Some(asset_id.to_owned()))
                            }
                        } else if let Some(rest) = entry_id.strip_prefix("post:") {
                            let mut parts = rest.splitn(2, ':');
                            let pid = parts.next().unwrap_or("");
                            let mid = parts.next().unwrap_or("");
                            if !pid.bytes().all(|b| b.is_ascii_digit()) || pid.is_empty() {
                                Ok(vec![source_error(request_id, "推荐帖子 ID 无效", SourceErrorKind::Config, None)])
                            } else {
                                let referer = if mid.bytes().all(|b| b.is_ascii_digit()) && !mid.is_empty() {
                                    format!("https://h5.ippzone.com/pp/post/{pid}?pid={pid}&mid={mid}&type=post")
                                } else {
                                    format!("https://h5.ippzone.com/pp/post/{pid}?pid={pid}&type=post")
                                };
                                Self::begin_resolve(host, state, request_id, referer)
                            }
                        } else {
                            Ok(vec![source_error(request_id, "不支持的皮皮搞笑帖子条目", SourceErrorKind::Config, None)])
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
        let (post_id, mid) = match parser::extract_post_identity(&referer) {
            Ok(value) => value,
            Err(message) => {
                return Ok(vec![source_error(request_id, message, SourceErrorKind::Config, None)]);
            }
        };
        let mid_json = mid.map_or("null".to_owned(), |v| v);
        let body = format!(r#"{{"mid":{mid_json},"pid":{post_id},"type":"post"}}"#);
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

    fn begin_post_page<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        folder_id: String,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let Some(rest) = folder_id.strip_prefix("post:") else {
            return Ok(vec![source_error(request_id, "无法识别帖子目录", SourceErrorKind::Config, None)]);
        };
        let mut parts = rest.splitn(2, ':');
        let pid = parts.next().unwrap_or("");
        let mid = parts.next().unwrap_or("");
        if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(vec![source_error(request_id, "帖子目录 ID 无效", SourceErrorKind::Config, None)]);
        }
        let referer = if mid.bytes().all(|b| b.is_ascii_digit()) && !mid.is_empty() {
            format!("https://h5.ippzone.com/pp/post/{pid}?pid={pid}&mid={mid}&type=post")
        } else {
            format!("https://h5.ippzone.com/pp/post/{pid}?pid={pid}&type=post")
        };
        let mid_json = if mid.is_empty() { "null".to_owned() } else { mid.to_owned() };
        let body = format!(r#"{{"mid":{mid_json},"pid":{pid},"type":"post"}}"#);
        Self::begin_http(
            host,
            state,
            request_id,
            SHARE_API_URL,
            "https://h5.pipigx.com".to_owned(),
            referer,
            body,
            PendingKind::PostPage { post_id: pid.to_owned(), folder_id },
        )
    }

    fn begin_user_profile_page<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        folder_id: String,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let Some(rest) = folder_id.strip_prefix("user:") else {
            return Ok(vec![source_error(request_id, "无法识别用户主页目录", SourceErrorKind::Config, None)]);
        };
        let mut parts = rest.splitn(2, ':');
        let member_id = parts.next().unwrap_or("");
        let source_post_id = parts.next().unwrap_or("0");
        if member_id.is_empty() || !member_id.bytes().all(|b| b.is_ascii_digit())
            || !source_post_id.bytes().all(|b| b.is_ascii_digit())
        {
            return Ok(vec![source_error(request_id, "用户主页 ID 无效", SourceErrorKind::Config, None)]);
        }
        let body = catalog::user_profile_request(member_id, source_post_id);
        Self::begin_http(
            host,
            state,
            request_id,
            USER_PROFILE_API_URL,
            "https://api.ippzone.com".to_owned(),
            "https://h5.ippzone.com/".to_owned(),
            body,
            PendingKind::UserProfile {
                member_id: member_id.to_owned(),
                folder_id,
            },
        )
    }

    fn begin_user_posts_page<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        folder_id: String,
        cursor: Option<String>,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let Some(member_id) = folder_id.strip_prefix("userposts:") else {
            return Ok(vec![source_error(request_id, "无法识别用户帖子目录", SourceErrorKind::Config, None)]);
        };
        if member_id.is_empty() || !member_id.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(vec![source_error(request_id, "用户 ID 无效", SourceErrorKind::Config, None)]);
        }
        let body = catalog::user_posts_request(member_id, cursor.as_deref());
        Self::begin_http(
            host,
            state,
            request_id,
            USER_POSTS_API_URL,
            "https://api.ippzone.com".to_owned(),
            "https://h5.ippzone.com/".to_owned(),
            body,
            PendingKind::UserPosts {
                member_id: member_id.to_owned(),
                folder_id,
            },
        )
    }

    fn begin_topics_page<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        folder_id: String,
        cursor: Option<String>,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let body = catalog::topics_request(cursor.as_deref());
        Self::begin_http(
            host,
            state,
            request_id,
            TOPICS_API_URL,
            "https://api.ippzone.com".to_owned(),
            "https://h5.ippzone.com/".to_owned(),
            body,
            PendingKind::Topics { folder_id },
        )
    }

    fn begin_topic_posts_page<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        folder_id: String,
        cursor: Option<String>,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let Some(topic_id) = folder_id.strip_prefix("topic:") else {
            return Ok(vec![source_error(request_id, "无法识别话题目录", SourceErrorKind::Config, None)]);
        };
        if topic_id.is_empty() || !topic_id.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(vec![source_error(request_id, "话题 ID 无效", SourceErrorKind::Config, None)]);
        }
        let body = catalog::topic_posts_request(topic_id, cursor.as_deref());
        Self::begin_http(
            host,
            state,
            request_id,
            TOPIC_POSTS_API_URL,
            "https://api.ippzone.com".to_owned(),
            "https://h5.ippzone.com/".to_owned(),
            body,
            PendingKind::TopicPosts {
                topic_id: topic_id.to_owned(),
                folder_id,
            },
        )
    }

    fn begin_comments_page<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        folder_id: String,
        cursor: Option<String>,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let (post_id, parent_review_id) = if let Some(rest) = folder_id.strip_prefix("comments:") {
            (rest.split(':').next().unwrap_or(""), None)
        } else if let Some(rest) = folder_id.strip_prefix("comment:") {
            let mut parts = rest.splitn(2, ':');
            let post_id = parts.next().unwrap_or("");
            let rid = parts.next().unwrap_or("");
            if rid.is_empty() || !rid.bytes().all(|b| b.is_ascii_digit()) {
                return Ok(vec![source_error(request_id, "评论 ID 无效", SourceErrorKind::Config, None)]);
            }
            (post_id, Some(rid))
        } else {
            return Ok(vec![source_error(request_id, "无法识别评论目录", SourceErrorKind::Config, None)]);
        };
        if post_id.is_empty() || !post_id.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(vec![source_error(request_id, "评论对应的帖子 ID 无效", SourceErrorKind::Config, None)]);
        }

        // Top-level comments and a comment's flat replies are different Android API calls.
        let (url, body) = if let Some(parent_id) = parent_review_id {
            (
                SUBCOMMENTS_API_URL,
                comments::sub_comments_request(post_id, parent_id, cursor.as_deref()),
            )
        } else {
            (
                COMMENTS_API_URL,
                comments::comments_request(post_id, cursor.as_deref()),
            )
        };
        Self::begin_http(
            host,
            state,
            request_id,
            url,
            "https://api.ippzone.com".to_owned(),
            "https://h5.ippzone.com/".to_owned(),
            body,
            PendingKind::Comments {
                post_id: post_id.to_owned(),
                folder_id,
                cursor,
            },
        )
    }

    fn begin_search_browse<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        query: String,
        cursor: Option<String>,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let body = catalog::search_request(&query, cursor.as_deref());
        Self::begin_http(
            host,
            state,
            request_id,
            SEARCH_API_URL,
            "https://api.ippzone.com".to_owned(),
            "https://h5.ippzone.com/".to_owned(),
            body,
            PendingKind::Search { query, cursor },
        )
    }

    fn begin_recommend_browse<H: Host>(
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        cursor: Option<String>,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let body = catalog::recommend_request(cursor.as_deref(), &state.feed_session_id);
        Self::begin_http(
            host,
            state,
            request_id,
            RECOMMEND_API_URL,
            "https://api.ippzone.com".to_owned(),
            "https://h5.ippzone.com/".to_owned(),
            body,
            PendingKind::Recommend { cursor },
        )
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
        let body_blob = host.blob(body.as_bytes())?;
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
        let operation_id = submit?;
        state.pending.insert(operation_id, PendingRequest {
            request_id,
            kind,
            stream: None,
            body: Vec::new(),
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
            // A completion from an obsolete generation is deliberately ignored.
            return Ok(Vec::new());
        };

        if pending.stream.is_none() {
            match completed::<HttpResult>(result) {
                Ok(HttpResult::Response { stream_handle, status, .. }) => {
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
                            Err(error)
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
                    let chunk = host.take_blob(read.blob)?;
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
                        return Ok(Self::finish_response(pending));
                    }
                    let stream = pending.stream.ok_or(ErrorCode::StaleHandle)?;
                    match host.submit(&Task::HttpRead { handle: stream, len: READ_CHUNK_BYTES }) {
                        Ok(next_op) => {
                            state.pending.insert(next_op, pending);
                            Ok(Vec::new())
                        }
                        Err(error) => {
                            host.close(stream);
                            Err(error)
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

    fn finish_response(pending: PendingRequest) -> Vec<HostCommand> {
        let value: Value = match iris_plugin_sdk::serde_json::from_slice(&pending.body) {
            Ok(value) => value,
            Err(_) => {
                return vec![source_error(
                    pending.request_id,
                    "皮皮搞笑返回了无法识别的数据",
                    SourceErrorKind::Network,
                    None,
                )];
            }
        };
        match pending.kind {
            PendingKind::Resolve { referer, post_id, media_id } => {
                let post = match parser::parse_share_response(&value, &post_id) {
                    Ok(post) => post,
                    Err(message) => {
                        return vec![source_error(pending.request_id, message, SourceErrorKind::NotFound, None)];
                    }
                };
                let Some(item) = media_id.as_deref()
                    .and_then(|id| post.media.iter().find(|item| item.id == id))
                    .or_else(|| post.media.first())
                else {
                    return vec![source_error(pending.request_id, "帖子中没有可用媒体资源", SourceErrorKind::NotFound, None)];
                };
                let kind = match item.kind {
                    parser::MediaKind::Video => SourceEntryKind::Video,
                    parser::MediaKind::Image => SourceEntryKind::Photo,
                };
                let resource = RemoteResource {
                    url: item.url.clone(),
                    headers: vec![
                        ("User-Agent".into(), "Mozilla/5.0 (Linux; Android 14; K) AppleWebKit/537.36 Chrome/132.0.0.0 Mobile Safari/537.36".into()),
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
                let title = if post.text.is_empty() { post.title } else { post.text.chars().take(200).collect() };
                vec![StreamBuilder::direct_http(resource)
                    .title(title)
                    .kind(kind)
                    .details(details)
                    .into_command(pending.request_id)]
            }
            PendingKind::Recommend { cursor } => {
                match catalog::parse_recommend_page(&value, cursor.as_deref()) {
                    Ok(page) => vec![HostCommand::ProvideSourcePage {
                        request_id: pending.request_id,
                        page: Box::new(page),
                    }],
                    Err(message) => vec![source_error(
                        pending.request_id,
                        message,
                        SourceErrorKind::Network,
                        None,
                    )],
                }
            }
            PendingKind::Search { query, cursor: _ } => {
                match catalog::parse_search_page(&value, &query) {
                    Ok(page) => vec![HostCommand::ProvideSourcePage {
                        request_id: pending.request_id,
                        page: Box::new(page),
                    }],
                    Err(message) => vec![source_error(
                        pending.request_id,
                        message,
                        SourceErrorKind::Network,
                        None,
                    )],
                }
            }
            PendingKind::Comments { post_id, folder_id, cursor } => {
                match comments::parse_comments_page(&value, &post_id, &folder_id, cursor.as_deref()) {
                    Ok(page) => vec![HostCommand::ProvideSourcePage {
                        request_id: pending.request_id,
                        page: Box::new(page),
                    }],
                    Err(message) => vec![source_error(
                        pending.request_id,
                        message,
                        SourceErrorKind::Network,
                        None,
                    )],
                }
            }
            PendingKind::Topics { folder_id } => {
                match catalog::parse_topics_page(&value, &folder_id) {
                    Ok(page) => vec![HostCommand::ProvideSourcePage {
                        request_id: pending.request_id,
                        page: Box::new(page),
                    }],
                    Err(message) => vec![source_error(
                        pending.request_id,
                        message,
                        SourceErrorKind::Network,
                        None,
                    )],
                }
            }
            PendingKind::TopicPosts { topic_id, folder_id } => {
                match catalog::parse_topic_posts_page(&value, &topic_id, &folder_id) {
                    Ok(page) => vec![HostCommand::ProvideSourcePage {
                        request_id: pending.request_id,
                        page: Box::new(page),
                    }],
                    Err(message) => vec![source_error(
                        pending.request_id,
                        message,
                        SourceErrorKind::Network,
                        None,
                    )],
                }
            }
            PendingKind::UserProfile { member_id, folder_id } => {
                match catalog::parse_user_profile_page(&value, &member_id, &folder_id) {
                    Ok(page) => vec![HostCommand::ProvideSourcePage {
                        request_id: pending.request_id,
                        page: Box::new(page),
                    }],
                    Err(message) => vec![source_error(
                        pending.request_id,
                        message,
                        SourceErrorKind::Network,
                        None,
                    )],
                }
            }
            PendingKind::UserPosts { member_id, folder_id } => {
                match catalog::parse_user_posts_page(&value, &member_id, &folder_id) {
                    Ok(page) => vec![HostCommand::ProvideSourcePage {
                        request_id: pending.request_id,
                        page: Box::new(page),
                    }],
                    Err(message) => vec![source_error(
                        pending.request_id,
                        message,
                        SourceErrorKind::Network,
                        None,
                    )],
                }
            }
            PendingKind::PostPage { post_id, folder_id } => {
                match catalog::parse_post_detail_page(&value, &post_id, &folder_id) {
                    Ok(page) => vec![HostCommand::ProvideSourcePage {
                        request_id: pending.request_id,
                        page: Box::new(page),
                    }],
                    Err(message) => vec![source_error(
                        pending.request_id,
                        message,
                        SourceErrorKind::NotFound,
                        None,
                    )],
                }
            }
        }
    }
}

iris_plugin_sdk::export_typed_plugin!(Plugin, |plugin, event| {
    let mut host = iris_plugin_sdk::client::WasmHost;
    plugin.on_event(&mut host, event)
});

#[cfg(test)]
mod tests {
    use super::feed_session_id;
    use iris_plugin_sdk::api::v2::Id;

    #[test]
    fn feed_session_id_is_stable_and_unique_per_window() {
        assert_eq!(
            feed_session_id(Id(1)),
            "00000000-0000-4000-8000-000000000001"
        );
        assert_ne!(feed_session_id(Id(1)), feed_session_id(Id(2)));
        assert_eq!(feed_session_id(Id(42)), feed_session_id(Id(42)));
    }
}
