//! Authenticated playback transport. FFmpeg's HTTP `headers` option is also used
//! for redirects and inherited by HLS child contexts. Keep credentials in Iris and
//! give libmpv encrypted, playback-scoped resource URLs instead.

mod playlist;
mod transfer;

use transfer::{
    RelayError, copy_stream, ensure_identity, reject_busy, sniff_media_prefix, valid_range,
    write_error_response,
};

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use mio::{Events, Interest, Poll, Token, Waker};
#[doc(hidden)]
pub use playlist::fuzz_hls;
use playlist::{is_hls, rewrite_playlist};
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use url::Url;

use iris_base::net::hls::is_hls_prefix_undecided;
use iris_base::net::http_client::{
    HttpCancel, HttpStream, NetworkScope, Request, open_stream, validate_stream_url,
};
use iris_base::net::loopback_http::{
    ClientHub, HttpMethod, HttpRequestError, enter_nonblocking_body, parse_http_request,
    read_request,
};
use iris_base::rt::{CheckedIdCounter, ThreadRole, budget, spawn_thread};

use super::model::fetch_subtitle;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_URL: usize = 2800;
const MAX_REQUEST: usize = 24 * 1024;
const MAX_PLAYLIST: usize = 4 * 1024 * 1024;
const MAX_ADAPTIVE_SNIFF: usize = 4096;
const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);
const RELAY_LISTENERS: usize = budget::MEDIA_RELAY_LISTENERS_GLOBAL;
const RELAY_REAPERS: usize = budget::MEDIA_RELAY_REAPERS_GLOBAL;
const RELAY_WORKERS: usize = budget::MEDIA_RELAY_WORKERS_PER_RELAY;
const GLOBAL_WORKERS: usize = budget::MEDIA_RELAY_WORKERS_GLOBAL;
const SLOT_WAIT: Duration = Duration::from_secs(1);

struct ProbeTimer {
    started: Instant,
    outcome: &'static str,
}

impl Drop for ProbeTimer {
    fn drop(&mut self) {
        log::debug!(
            "playlist probe completed: outcome={} elapsed_ms={:.3}",
            self.outcome,
            self.started.elapsed().as_secs_f64() * 1000.0,
        );
    }
}

#[derive(Default)]
struct RelayCounts {
    listeners: usize,
    reapers: usize,
    workers: usize,
}

/// Session-scoped media relay thread budget (replaces process-wide mutable statics).
/// Recovering from poison keeps drop guards from panicking while a worker unwinds.
#[derive(Clone, Default)]
pub(super) struct RelayWorkerBudget(Arc<Mutex<RelayCounts>>);

impl RelayWorkerBudget {
    fn lock(&self) -> std::sync::MutexGuard<'_, RelayCounts> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn acquire_listener(&self) -> Result<ListenerSlot> {
        let mut counts = self.lock();
        if counts.listeners >= RELAY_LISTENERS {
            bail!(io::Error::new(
                io::ErrorKind::WouldBlock,
                "thread budget exceeded for iris-media-relay",
            ));
        }
        counts.listeners += 1;
        Ok(ListenerSlot(self.clone()))
    }

    fn try_acquire_reaper(&self) -> Option<ReaperSlot> {
        let mut counts = self.lock();
        if counts.reapers >= RELAY_REAPERS {
            return None;
        }
        counts.reapers += 1;
        Some(ReaperSlot(self.clone()))
    }
}

struct ListenerSlot(RelayWorkerBudget);
impl Drop for ListenerSlot {
    fn drop(&mut self) {
        self.0.lock().listeners -= 1;
    }
}

struct ReaperSlot(RelayWorkerBudget);
impl Drop for ReaperSlot {
    fn drop(&mut self) {
        self.0.lock().reapers -= 1;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RouteKind {
    Media,
    Key,
    Playlist,
    Subtitle,
}

impl RouteKind {
    fn tag(self) -> &'static str {
        match self {
            Self::Media => "m",
            Self::Key => "k",
            Self::Playlist => "p",
            Self::Subtitle => "s",
        }
    }
}

/// Each token authorizes one exact URL. No mutable playlist index is retained for live streams.
struct Routes {
    key: LessSafeKey,
    nonce: CheckedIdCounter,
    authority: SocketAddr,
    authority_str: String,
}

fn format_aad(tag: &str, ext: &str, buf: &mut [u8; 24]) -> Option<usize> {
    let total = tag.len() + 1 + ext.len();
    if total > buf.len() {
        return None;
    }
    buf[..tag.len()].copy_from_slice(tag.as_bytes());
    buf[tag.len()] = b':';
    buf[tag.len() + 1..total].copy_from_slice(ext.as_bytes());
    Some(total)
}

impl Routes {
    fn new(authority: SocketAddr) -> Result<Self> {
        let mut bytes = [0; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| anyhow!("could not generate playback key"))?;
        let key = UnboundKey::new(&CHACHA20_POLY1305, &bytes)
            .map_err(|_| anyhow!("invalid playback key"))?;
        Ok(Self {
            key: LessSafeKey::new(key),
            nonce: CheckedIdCounter::new(0),
            authority,
            authority_str: authority.to_string(),
        })
    }

    fn seal(&self, url: &Url, kind: RouteKind, fallback_ext: &str) -> Result<String> {
        let url_bytes = url.as_str().as_bytes();
        ensure!(url_bytes.len() <= MAX_URL, "media URL exceeds limit");
        // FFmpeg checks the suffix of HLS segments. Expose only known format hints.
        let ext = match kind {
            RouteKind::Playlist => "m3u8",
            RouteKind::Key => "key",
            RouteKind::Media | RouteKind::Subtitle => url
                .path_segments()
                .and_then(|mut parts| parts.next_back())
                .and_then(|name| name.rsplit_once('.'))
                .and_then(|(_, suffix)| {
                    [
                        "mp4", "m4v", "m4a", "m4s", "cmfv", "cmfa", "ts", "m2ts", "aac", "ac3",
                        "ec3", "mp3", "vtt", "webvtt", "srt", "ass", "ssa", "webm", "mkv", "mov",
                        "ogg", "flac", "wav", "jpg", "jpeg", "png", "heic", "avif", "webp", "key",
                    ]
                    .into_iter()
                    .find(|ext| ext.eq_ignore_ascii_case(suffix))
                })
                .unwrap_or(fallback_ext),
        };
        let sequence = self
            .nonce
            .next()
            .ok_or_else(|| anyhow!("exhausted playback resource identifiers"))?;
        let mut iv = [0; 12];
        iv[4..].copy_from_slice(&sequence.to_be_bytes());
        let mut sealed = Vec::with_capacity(url_bytes.len() + 16);
        sealed.extend_from_slice(url_bytes);
        let tag = kind.tag();
        let mut aad_buf = [0u8; 24];
        let aad_owned;
        let aad_slice: &[u8] = if let Some(n) = format_aad(tag, ext, &mut aad_buf) {
            &aad_buf[..n]
        } else {
            aad_owned = format!("{tag}:{ext}");
            aad_owned.as_bytes()
        };
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(iv),
                Aad::from(aad_slice),
                &mut sealed,
            )
            .map_err(|_| anyhow!("cannot authorize playback resource"))?;
        let b64_len = sealed.len().div_ceil(3) * 4;
        let mut out =
            String::with_capacity(12 + self.authority_str.len() + 16 + b64_len + ext.len());
        let _ = write!(out, "http://{}/{tag}/{sequence:x}/", self.authority_str);
        URL_SAFE_NO_PAD.encode_string(&sealed, &mut out);
        out.push('.');
        out.push_str(ext);
        Ok(out)
    }

    fn open(&self, path: &str) -> Result<(Url, RouteKind)> {
        let (tag, tail) = path
            .strip_prefix('/')
            .and_then(|p| p.split_once('/'))
            .context("invalid playback route")?;
        let kind = match tag {
            "m" => RouteKind::Media,
            "k" => RouteKind::Key,
            "p" => RouteKind::Playlist,
            "s" => RouteKind::Subtitle,
            _ => bail!("invalid playback route kind"),
        };
        let (sequence, payload) = tail.split_once('/').context("invalid playback route")?;
        let (payload, ext) = payload.rsplit_once('.').context("invalid playback route")?;
        let mut iv = [0; 12];
        iv[4..].copy_from_slice(&u64::from_str_radix(sequence, 16)?.to_be_bytes());
        let mut bytes = URL_SAFE_NO_PAD.decode(payload)?;
        let mut aad_buf = [0u8; 24];
        let aad_owned;
        let aad_slice: &[u8] = if let Some(n) = format_aad(tag, ext, &mut aad_buf) {
            &aad_buf[..n]
        } else {
            aad_owned = format!("{tag}:{ext}");
            aad_owned.as_bytes()
        };
        let plain = self
            .key
            .open_in_place(
                Nonce::assume_unique_for_key(iv),
                Aad::from(aad_slice),
                &mut bytes,
            )
            .map_err(|_| anyhow!("invalid playback capability"))?;
        Ok((validate_stream_url(std::str::from_utf8(plain)?)?, kind))
    }
}

pub(super) struct Service {
    routes: Routes,
    scope: NetworkScope,
    headers: BTreeMap<String, String>,
    cancel: HttpCancel,
    workers: AtomicUsize,
    budget: RelayWorkerBudget,
    hub: Arc<ClientHub>,
    wake: Waker,
    client_timeout: Duration,
}

pub(super) struct PlaybackRelay {
    service: Arc<Service>,
    listener: Option<thread::JoinHandle<()>>,
}

impl PlaybackRelay {
    pub(super) fn start_with_budget(
        url: Url,
        headers: BTreeMap<String, String>,
        budget: &RelayWorkerBudget,
    ) -> Result<Self> {
        Self::start_with_timeouts(url, headers, budget, CLIENT_TIMEOUT, SLOT_WAIT)
    }

    pub(super) fn start_with_timeouts(
        url: Url,
        headers: BTreeMap<String, String>,
        budget: &RelayWorkerBudget,
        client_timeout: Duration,
        slot_wait: Duration,
    ) -> Result<Self> {
        const LISTENER: Token = Token(0);
        const WAKE: Token = Token(1);
        let listener_slot = budget.acquire_listener()?;
        let mut listener =
            mio::net::TcpListener::bind(SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0)))?;
        let mut poll = Poll::new()?;
        let registry = poll.registry().try_clone()?;
        let wake = Waker::new(poll.registry(), WAKE)?;
        poll.registry()
            .register(&mut listener, LISTENER, Interest::READABLE)?;
        let service = Arc::new(Service {
            routes: Routes::new(listener.local_addr()?)?,
            scope: NetworkScope::new(url),
            headers,
            cancel: HttpCancel::default(),
            workers: AtomicUsize::new(0),
            budget: budget.clone(),
            hub: Arc::new(ClientHub::new(registry, 2)),
            wake,
            client_timeout,
        });
        let server = Arc::clone(&service);
        let listener = spawn_thread(ThreadRole::MediaRelayListener, move || {
            let _listener_slot = listener_slot;
            let mut events = Events::with_capacity(16);
            let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();
            let mut waiting: Option<(TcpStream, Instant)> = None;
            let mut accept_ready = false;
            while !server.cancel.is_cancelled() {
                if let Some((socket, deadline)) = waiting.take() {
                    if let Some(worker) = server.try_reserve_worker() {
                        workers.retain(|w| !w.is_finished());
                        if let Some(handle) = server.spawn_worker(worker, socket) {
                            workers.push(handle);
                        }
                    } else if Instant::now() >= deadline {
                        reject_busy(socket, MAX_REQUEST);
                    } else {
                        waiting = Some((socket, deadline));
                    }
                }
                if waiting.is_none() && accept_ready {
                    while !server.cancel.is_cancelled() {
                        match listener.accept() {
                            Ok((socket, _)) => {
                                let socket = TcpStream::from(socket);
                                workers.retain(|w| !w.is_finished());
                                if let Some(worker) = server.try_reserve_worker() {
                                    if let Some(handle) = server.spawn_worker(worker, socket) {
                                        workers.push(handle);
                                    }
                                } else {
                                    waiting = Some((socket, Instant::now() + slot_wait));
                                    break;
                                }
                            }
                            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                                accept_ready = false;
                                break;
                            }
                            Err(err)
                                if matches!(
                                    err.kind(),
                                    io::ErrorKind::Interrupted
                                        | io::ErrorKind::ConnectionReset
                                        | io::ErrorKind::ConnectionAborted
                                ) =>
                            {
                                continue;
                            }
                            Err(err) => {
                                log::warn!("relay accept failed: {err}");
                                break;
                            }
                        }
                    }
                }
                let timeout = if let Some((_, deadline)) = waiting {
                    Some(
                        deadline
                            .saturating_duration_since(Instant::now())
                            .min(Duration::from_millis(10)),
                    )
                } else if accept_ready {
                    Some(Duration::from_millis(20))
                } else {
                    None
                };
                match poll.poll(&mut events, timeout) {
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                    Ok(()) => (),
                }
                for event in &events {
                    match event.token() {
                        LISTENER => accept_ready = true,
                        WAKE => (),
                        _ => server.hub.dispatch_event(event),
                    }
                }
            }
            server.cancel.cancel();
            if let Some((socket, _)) = waiting {
                drop(socket);
            }
            for worker in workers {
                let _ = worker.join();
            }
        })?;
        Ok(Self {
            service,
            listener: Some(listener),
        })
    }

    pub(super) fn url(&self, url: &Url) -> Result<String> {
        self.service.routes.seal(url, RouteKind::Media, "media")
    }

    pub(super) fn subtitle_url(&self, url: &Url) -> Result<String> {
        self.service.routes.seal(url, RouteKind::Subtitle, "srt")
    }

    pub(super) fn service(&self) -> Arc<Service> {
        self.service.clone()
    }

    pub(super) fn cancel(&self) {
        self.service.cancel.cancel();
        // Synchronize with the admission check before waking the listener.
        let _workers = self.service.budget.lock();
        let _ = self.service.wake.wake();
    }
}

impl Drop for PlaybackRelay {
    fn drop(&mut self) {
        self.cancel();
        if let Some(listener) = self.listener.take() {
            if listener.is_finished() {
                let _ = listener.join();
            } else if let Some(reaper_slot) = self.service.budget.try_acquire_reaper() {
                let handle = Arc::new(Mutex::new(Some(listener)));
                let bg = Arc::clone(&handle);
                if spawn_thread(ThreadRole::MediaRelayReaper, move || {
                    let _reaper_slot = reaper_slot;
                    if let Some(h) = bg.lock().unwrap_or_else(PoisonError::into_inner).take() {
                        let _ = h.join();
                    }
                })
                .is_err()
                    && let Some(h) = handle.lock().unwrap_or_else(PoisonError::into_inner).take()
                {
                    let _ = h.join();
                }
            } else {
                let _ = listener.join();
            }
        }
    }
}

struct Worker(Arc<Service>);

impl Drop for Worker {
    fn drop(&mut self) {
        let mut active = self.0.budget.lock();
        self.0.workers.fetch_sub(1, Ordering::Relaxed);
        active.workers -= 1;
        drop(active);
        let _ = self.0.wake.wake();
    }
}

impl Service {
    fn try_reserve_worker(self: &Arc<Self>) -> Option<Worker> {
        let mut active = self.budget.lock();
        if self.cancel.is_cancelled()
            || active.workers >= GLOBAL_WORKERS
            || self.workers.load(Ordering::Relaxed) >= RELAY_WORKERS
        {
            return None;
        }
        active.workers += 1;
        self.workers.fetch_add(1, Ordering::Relaxed);
        Some(Worker(Arc::clone(self)))
    }

    fn spawn_worker(
        self: &Arc<Self>,
        worker: Worker,
        mut socket: TcpStream,
    ) -> Option<thread::JoinHandle<()>> {
        let fallback = socket.try_clone();
        match spawn_thread(ThreadRole::MediaRelayWorker, move || {
            let service = &worker.0;
            let Ok(_registration) = service.cancel.register(&socket) else {
                return;
            };
            let mut committed = false;
            match service.serve(&mut socket, &mut committed) {
                Ok(()) => {
                    // Signal EOF after queued bytes, before releasing the worker’s
                    // socket handles. On Windows a slow loopback reader can otherwise
                    // see a reset after the final chunk instead of a clean EOF.
                    let _ = socket.shutdown(std::net::Shutdown::Write);
                }
                Err(err) if !committed => write_error_response(&mut socket, err),
                Err(_) => {}
            }
        }) {
            Ok(handle) => Some(handle),
            Err(err) => {
                log::warn!("media relay worker spawn failed: {err}");
                if let Ok(fallback_sock) = fallback {
                    reject_busy(fallback_sock, MAX_REQUEST);
                }
                None
            }
        }
    }

    fn serve(
        &self,
        socket: &mut TcpStream,
        committed: &mut bool,
    ) -> std::result::Result<(), RelayError> {
        socket
            .set_write_timeout(Some(self.client_timeout))
            .map_err(|_| RelayError::BadGateway)?;
        let raw =
            read_request(socket, self.client_timeout, MAX_REQUEST).map_err(|err| {
                match err.kind() {
                    io::ErrorKind::TimedOut => RelayError::Timeout,
                    io::ErrorKind::InvalidData => RelayError::Request(HttpRequestError::BadRequest),
                    _ => RelayError::BadGateway,
                }
            })?;
        let _ = socket.set_nodelay(true);
        let parsed =
            parse_http_request(&raw, &self.routes.authority_str).map_err(RelayError::Request)?;
        if let Some(value) = parsed.range
            && !valid_range(value)
        {
            return Err(RelayError::Request(HttpRequestError::RangeNotSatisfiable));
        }
        let method = match parsed.method {
            HttpMethod::Get => "GET",
            HttpMethod::Head => "HEAD",
        };
        let (url, kind) = self
            .routes
            .open(parsed.path)
            .map_err(|_| RelayError::Request(HttpRequestError::Forbidden))?;
        self.serve_route(socket, method, parsed.range, url, kind, committed)
            .map_err(|_| RelayError::BadGateway)
    }

    fn serve_route(
        &self,
        socket: &mut TcpStream,
        method: &str,
        range: Option<&str>,
        url: Url,
        kind: RouteKind,
        committed: &mut bool,
    ) -> Result<()> {
        let req_cancel = self.cancel.child()?;
        let mut client_watch = self.hub.watch(socket, req_cancel.clone())?;
        if kind == RouteKind::Subtitle {
            // Remote attachments share the media's address policy even when
            // their origin has no access to the media request headers.
            let empty = BTreeMap::new();
            let source = self.scope.source();
            let headers = if source.origin() == url.origin() {
                &self.headers
            } else {
                &empty
            };
            let credentials = if source.origin() == url.origin()
                && url.username().is_empty()
                && url.password().is_none()
            {
                source
            } else {
                &url
            };
            let text = fetch_subtitle(&url, headers, credentials, &self.scope, &req_cancel)?;
            *committed = true;
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
                text.len()
            )?;
            if method == "GET" {
                socket.write_all(text.as_bytes())?;
            }
            return Ok(());
        }
        let playlist = kind == RouteKind::Playlist;
        let deadline = playlist.then(|| Instant::now() + REQUEST_TIMEOUT);
        let mut response = self.open(
            url,
            method,
            if playlist { None } else { range },
            deadline,
            &req_cancel,
        )?;
        if !matches!(response.status, 200 | 206) {
            *committed = true;
            write!(
                socket,
                "HTTP/1.1 {} Upstream response\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                response.status
            )?;
            return Ok(());
        }
        ensure_identity(&response)?;

        if playlist && method == "GET" {
            ensure!(response.status == 200, "incomplete HLS playlist");
            let mut data = Vec::new();
            response
                .body()
                .take(MAX_PLAYLIST as u64 + 1)
                .read_to_end(&mut data)?;
            ensure!(
                data.len() <= MAX_PLAYLIST,
                "HLS playlist exceeds byte limit"
            );
            let text = rewrite_playlist(std::str::from_utf8(&data)?, &response.url, &self.routes)?;
            *committed = true;
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
                text.len()
            )?;
            socket.write_all(text.as_bytes())?;
            return Ok(());
        }

        let sniffed = if kind == RouteKind::Media
            && method == "GET"
            && range.is_none_or(|r| r.starts_with("bytes=0-"))
        {
            sniff_media_prefix(response.body(), MAX_ADAPTIVE_SNIFF)?
        } else {
            Vec::new()
        };
        let chunked = method == "GET" && !response.headers.contains_key("content-length");
        *committed = true;
        let mut head = String::with_capacity(256);
        let _ = write!(
            head,
            "HTTP/1.1 {} OK\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Type: application/octet-stream\r\n",
            response.status
        );
        for name in ["content-length", "content-range", "accept-ranges"] {
            if playlist {
                continue;
            }
            if let Some(value) = response.headers.get(name) {
                let _ = write!(head, "{name}: {value}\r\n");
            }
        }
        if chunked {
            head.push_str("Transfer-Encoding: chunked\r\n");
        }
        head.push_str("\r\n");
        socket.write_all(head.as_bytes())?;
        if method == "GET" {
            // Switch to nonblocking writes with NO SO_SNDTIMEO before streaming
            // body bytes so long pauses or full demuxer caches never time out or
            // trigger Winsock SO_SNDTIMEO partial-write hazards.
            enter_nonblocking_body(socket)?;
            let mut combined = io::Cursor::new(sniffed).chain(response.body());
            copy_stream(
                &mut combined,
                socket,
                chunked,
                &mut client_watch,
                &req_cancel,
            )?;
        }
        Ok(())
    }

    fn open(
        &self,
        url: Url,
        method: &str,
        range: Option<&str>,
        deadline: Option<Instant>,
        cancel: &HttpCancel,
    ) -> Result<HttpStream> {
        open_stream(
            Request {
                method,
                url,
                headers: &self.headers,
                body: None,
                range,
            },
            &self.scope,
            cancel,
            deadline,
        )
    }

    #[cfg(test)]
    pub(super) fn playlist_url(&self, candidate: &str) -> Result<Option<String>> {
        self.playlist_url_with_cancel(candidate, None)
    }

    pub(super) fn playlist_url_cancellable(
        &self,
        candidate: &str,
        probe_cancel: &HttpCancel,
    ) -> Result<Option<String>> {
        self.playlist_url_with_cancel(candidate, Some(probe_cancel))
    }

    fn playlist_url_with_cancel(
        &self,
        candidate: &str,
        probe_cancel: Option<&HttpCancel>,
    ) -> Result<Option<String>> {
        let url = Url::parse(candidate)?;
        if url.port() != Some(self.routes.authority.port()) || url.host_str() != Some("127.0.0.1") {
            return Ok(None);
        }
        let Ok((source, RouteKind::Media)) = self.routes.open(url.path()) else {
            return Ok(None);
        };
        if &source != self.scope.source() {
            return Ok(None);
        }
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        let mut probe_timer = ProbeTimer {
            started: Instant::now(),
            outcome: "failed",
        };
        let cancel = match probe_cancel {
            Some(extra) => {
                let child = self.cancel.child()?;
                extra.link(&child)?;
                child
            }
            None => self.cancel.clone(),
        };
        let probe_range = format!("bytes=0-{}", MAX_ADAPTIVE_SNIFF - 1);
        let mut response = self.open(
            source.clone(),
            "GET",
            Some(&probe_range),
            Some(deadline),
            &cancel,
        )?;
        if !matches!(response.status, 200 | 206) {
            response = self.open(source.clone(), "GET", None, Some(deadline), &cancel)?;
        }
        ensure!(
            matches!(response.status, 200 | 206),
            "media probe failed with HTTP {}",
            response.status
        );
        ensure_identity(&response)?;
        let mut prefix = vec![0u8; MAX_ADAPTIVE_SNIFF];
        let mut used = 0;
        while used < prefix.len() && is_hls_prefix_undecided(&prefix[..used]) {
            match response.body().read(&mut prefix[used..]) {
                Ok(0) => break,
                Ok(n) => used += n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            }
        }
        ensure!(!cancel.is_cancelled(), "playlist probe cancelled");
        let hls = is_hls(&prefix[..used]);
        probe_timer.outcome = if hls { "hls" } else { "non_hls" };
        drop(probe_timer);
        if hls {
            Ok(Some(self.routes.seal(
                &source,
                RouteKind::Playlist,
                "m3u8",
            )?))
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests;
