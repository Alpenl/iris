//! First-stage anonymous Pipi Gaoxiao URL resolver for Iris.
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

const API_URL: &str = "https://h5.ippzone.com/ppapi/share/fetch_content";
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const READ_CHUNK_BYTES: u32 = 256 * 1024;

#[derive(Default)]
pub struct Plugin {
    windows: BTreeMap<Id, WindowState>,
}

#[derive(Default)]
struct WindowState {
    generation: Generation,
    pending: BTreeMap<Id, PendingRequest>,
}

struct PendingRequest {
    request_id: Id,
    referer: String,
    post_id: String,
    stream: Option<Id>,
    body: Vec<u8>,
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
                    // Iris revokes operations from the old context generation.
                    state.pending.clear();
                    state.generation = generation;
                }
                match *body {
                    HostEvent::ResolveUrl { request_id, url } => {
                        self.begin_resolve(host, state, request_id, url)
                    }
                    HostEvent::Completed { operation_id, result, .. } => {
                        self.complete(host, state, operation_id, result)
                    }
                    _ => Ok(Vec::new()),
                }
            }
            _ => Ok(Vec::new()),
        }
    }

    fn begin_resolve<H: Host>(
        &self,
        host: &mut H,
        state: &mut WindowState,
        request_id: Id,
        referer: String,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let (post_id, mid) = match parser::extract_post_identity(&referer) {
            Ok(value) => value,
            Err(message) => {
                return Ok(vec![source_error(request_id, message, SourceErrorKind::Config, None)]);
            }
        };
        let mid_json = mid.map_or("null".to_owned(), |v| v);
        let body = format!(r#"{{"mid":{mid_json},"pid":{post_id},"type":"post"}}"#);
        let body_blob = host.blob(body.as_bytes())?;
        let submit = host.submit(&Task::HttpStart {
            method: "POST".into(),
            url: API_URL.into(),
            headers: vec![
                ("Content-Type".into(), "application/json;charset=utf-8".into()),
                ("Origin".into(), "https://h5.ippzone.com".into()),
                ("Referer".into(), referer.clone()),
                ("User-Agent".into(), "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/132.0.0.0 Safari/537.36".into()),
            ],
            body_handle: Some(body_blob),
            stream_body: false,
            follow_redirects: true,
            timeout_ms: Some(15_000),
            origin_grant: None,
        });
        host.close(body_blob);
        let operation_id = submit?;
        state.pending.insert(operation_id, PendingRequest {
            request_id,
            referer,
            post_id,
            stream: None,
            body: Vec::new(),
        });
        Ok(Vec::new())
    }

    fn complete<H: Host>(
        &self,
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
                        return Ok(self.finish_post(pending));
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

    fn finish_post(&self, pending: PendingRequest) -> Vec<HostCommand> {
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
        let post = match parser::parse_share_response(&value, &pending.post_id) {
            Ok(post) => post,
            Err(message) => {
                return vec![source_error(pending.request_id, message, SourceErrorKind::NotFound, None)];
            }
        };
        let item = &post.media[0];
        let kind = match item.kind {
            parser::MediaKind::Video => SourceEntryKind::Video,
            parser::MediaKind::Image => SourceEntryKind::Photo,
        };
        let resource = RemoteResource {
            url: item.url.clone(),
            headers: vec![
                ("User-Agent".into(), "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/132.0.0.0 Safari/537.36".into()),
                ("Referer".into(), pending.referer),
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
}

iris_plugin_sdk::export_typed_plugin!(Plugin, |plugin, event| {
    let mut host = iris_plugin_sdk::client::WasmHost;
    plugin.on_event(&mut host, event)
});
