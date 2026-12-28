//! Bounded read-ahead for immutable public video ranges. Only the control and
//! stream executors of one installed source in one window share this cache.
use super::{
    NetworkGrant, TransportKind,
    raw::{self, Headers, RawRequest, RawState},
};
use crate::{
    ledger::{Activity, Ledger, Reservation, Resource},
    pool::IoPool,
};
use iris_api::{
    RemoteResource,
    v2::{ErrorCode, Generation, Id, ViewportGesture},
};
use iris_base::net::{http_client::HttpCancel, range::ByteRangeSpec};
use std::{
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use url::Url;

const PREFIX: usize = 1536 << 10;
const TTL: Duration = Duration::from_secs(300);
const TIMEOUT: Duration = Duration::from_secs(6);

pub(crate) const HEAD: usize = 512 << 10;
const RECENT: usize = 3;
// Give the committed direction a head start during a burst. Reversing
// a drag releases the other ready candidate without waiting for this timer.
const DIRECTION_LEAD: Duration = Duration::from_millis(240);

pub(crate) type Targets<'a> = (
    &'a [RemoteResource],
    &'a std::collections::BTreeMap<ViewportGesture, u8>,
);

#[derive(Default, Clone)]
pub(crate) struct VideoPreloads {
    state: Arc<Mutex<WindowCache>>,
    // A preview store can only read the single prefix assigned to it.
    pub(super) offline: bool,
}

#[derive(Default)]
struct WindowCache {
    context: Option<Id>,
    direction: Option<ViewportGesture>,
    entries: Vec<Arc<Entry>>,
    secondary_after: Option<Instant>,
    // Only complete, public ranges survive a list change. Access to their
    // frames requires a fresh plugin command with an identical source.
    recent: std::collections::VecDeque<(Url, Headers, Arc<Prefix>)>,
}

impl WindowCache {
    fn retire(&mut self, context: Id) -> Vec<Arc<Entry>> {
        self.secondary_after = None;
        let old = std::mem::take(&mut self.entries);
        if self.context.replace(context) != Some(context) {
            self.recent.clear();
            self.direction = None;
            return old;
        }
        self.recent.retain(|(_, _, p)| Instant::now() < p.expires);
        for entry in old.iter().rev() {
            if let Some(prefix) = entry.ready.get()
                && prefix.complete()
                && Instant::now() < prefix.expires
            {
                self.recent
                    .push_front((entry.url.clone(), entry.headers.clone(), prefix.clone()));
            }
        }
        old
    }

    fn reuse(&mut self, url: &Url, headers: &Headers) -> Option<Arc<Prefix>> {
        let index = self
            .recent
            .iter()
            .position(|(u, h, _)| u == url && h == headers)?;
        let (_, _, p) = self.recent.remove(index)?;
        (Instant::now() < p.expires).then_some(p)
    }
}

pub(crate) struct Entry {
    id: Id,
    notified: OnceLock<()>,
    direction: Option<ViewportGesture>,
    gesture: OnceLock<ViewportGesture>,
    frame: OnceLock<Arc<Frame>>,
    url: Url,
    headers: Headers,
    generation: Generation,
    pub(crate) cancel: HttpCancel,
    ready: OnceLock<Arc<Prefix>>,
}

struct Frame {
    image: Arc<iris_core::player::PreviewFrame>,
    _memory: Reservation,
}

#[derive(PartialEq, Eq)]
pub(crate) struct GuestPreview {
    pub resource: String,
    pub size: Option<iris_api::v2::WireU64>,
    pub version: Id,
    pub expires: Option<iris_api::v2::WireU64>,
    pub transports: Vec<iris_api::v2::Capability>,
    // Blob handles are session-local. Retain no stream context bytes.
    pub digest: blake3::Hash,
}

struct Prefix {
    preview: OnceLock<(Option<GuestPreview>, Arc<Frame>)>,
    bytes: Mutex<Vec<u8>>,
    progress: std::sync::Condvar,
    total: u64,
    headers: Headers,
    expires: Instant,
    _memory: Reservation,
}

impl Prefix {
    fn len(&self) -> usize {
        self.bytes.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
    fn limit(&self) -> usize {
        self.total.min(PREFIX as u64) as usize
    }
    fn complete(&self) -> bool {
        self.len() == self.limit()
    }
    // Only an offline preview may wait for an in-flight range. Foreground
    // playback always goes to the network immediately on an incomplete hit.
    fn covers(&self, end: usize, preview: Option<&HttpCancel>) -> bool {
        if end > self.limit() {
            return false;
        }
        let mut bytes = self.bytes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cancel) = preview {
            let deadline = Instant::now() + Duration::from_secs(1);
            while bytes.len() < end {
                if cancel.is_cancelled()
                    || Instant::now() >= deadline
                    || Instant::now() >= self.expires
                {
                    return false;
                }
                bytes = self
                    .progress
                    .wait_timeout(bytes, Duration::from_millis(20))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        }
        bytes.len() >= end && Instant::now() < self.expires
    }
}

// A reader keeps the ledger reservation alive even if another episode opens.
pub(super) struct VideoSlice {
    prefix: Arc<Prefix>,
    position: usize,
    end: usize,
}

impl VideoSlice {
    pub(super) fn read(&mut self, out: &mut [u8]) -> usize {
        let n = out.len().min(self.end - self.position);
        out[..n].copy_from_slice(
            &self.prefix.bytes.lock().unwrap_or_else(|e| e.into_inner())
                [self.position..self.position + n],
        );
        self.position += n;
        n
    }
}

impl Entry {
    pub(crate) fn preview_bytes(&self) -> Option<u32> {
        self.direction.map(|_| iris_api::v2::CHUNK_LIMIT as u32)
    }
    fn current(&self, generation: Generation) -> bool {
        self.generation.media == generation.media && self.generation.context == generation.context
    }
    fn live(&self, generation: Generation) -> bool {
        self.current(generation)
            && !self.cancel.is_cancelled()
            && self.ready.get().is_some_and(|p| Instant::now() < p.expires)
    }
    pub(crate) fn bytes(&self, full: bool) -> Result<(Vec<u8>, bool), ErrorCode> {
        let prefix = self.ready.get().ok_or(ErrorCode::StaleHandle)?;
        let required = if full { prefix.limit() } else { 0 };
        if !prefix.covers(required, Some(&self.cancel)) || self.cancel.is_cancelled() {
            return Err(ErrorCode::StaleHandle);
        }
        let bytes = prefix.bytes.lock().unwrap_or_else(|e| e.into_inner());
        Ok((bytes.clone(), bytes.len() < prefix.limit()))
    }
    pub(crate) fn reuse_frame(&self, source: &Option<GuestPreview>) -> bool {
        if self.direction.is_some()
            && self.live(self.generation)
            && let Some((previous, frame)) = self.ready.get().and_then(|p| p.preview.get())
            && previous == source
        {
            log::debug!("video frame reused");
            return self.frame.set(frame.clone()).is_ok();
        }
        false
    }

    pub(crate) fn publish(
        &self,
        frame: iris_core::player::PreviewFrame,
        memory: Reservation,
        source: Option<GuestPreview>,
    ) {
        if self.live(self.generation) {
            log::debug!(
                "video frame ready width={} height={}",
                frame.width,
                frame.height
            );
            let frame = Arc::new(Frame {
                image: Arc::new(frame),
                _memory: memory,
            });
            if self.direction.is_some()
                && let Some(prefix) = self.ready.get()
            {
                let _ = prefix.preview.set((source, frame.clone()));
            }
            let _ = self.frame.set(frame);
        }
    }
}

impl VideoPreloads {
    pub(crate) fn notification_deadline(&self, generation: Generation) -> Option<Instant> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = state.secondary_after?;
        let other = state.entries.get(1)?;
        (other.notified.get().is_none() && other.live(generation)).then_some(deadline)
    }

    pub(crate) fn expedite(&self, generation: Generation, gesture: ViewportGesture) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.secondary_after.is_some()
            && state
                .entries
                .get(1)
                .is_some_and(|e| e.current(generation) && e.direction == Some(gesture))
        {
            state.secondary_after = None;
            return true;
        }
        false
    }

    pub(crate) fn notifications(
        &self,
        generation: Generation,
        now: Instant,
    ) -> Vec<(Id, RemoteResource)> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state
            .secondary_after
            .is_some_and(|deadline| now >= deadline)
            || state
                .entries
                .first()
                .is_some_and(|e| e.cancel.is_cancelled())
        {
            state.secondary_after = None;
        }
        let count = if state.secondary_after.is_some() {
            1
        } else {
            state.entries.len()
        };
        state
            .entries
            .iter()
            .take(count)
            .filter(|e| e.live(generation) && e.notified.set(()).is_ok())
            .map(|e| {
                (
                    e.id,
                    RemoteResource {
                        url: e.url.to_string(),
                        headers: e.headers.clone(),
                        origin_grant: None,
                    },
                )
            })
            .collect()
    }
    pub(crate) fn frame(
        &self,
        generation: Generation,
        gesture: ViewportGesture,
    ) -> Option<(Id, Arc<iris_core::player::PreviewFrame>)> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entries = &state.entries;
        let e = entries
            .iter()
            .find(|e| e.gesture.get() == Some(&gesture) && e.live(generation))?;
        Some((e.id, e.frame.get()?.image.clone()))
    }
    pub(crate) fn claim(
        &self,
        id: Id,
        generation: Generation,
        gesture: ViewportGesture,
    ) -> Result<Arc<Entry>, ErrorCode> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entries = &state.entries;
        if entries.iter().any(|e| e.gesture.get() == Some(&gesture)) {
            return Err(ErrorCode::StaleHandle);
        }
        let entry = entries
            .iter()
            .find(|e| {
                e.id == id
                    && e.direction.is_none_or(|g| g == gesture)
                    && e.notified.get().is_some()
                    && e.live(generation)
            })
            .ok_or(ErrorCode::StaleHandle)?;
        entry
            .gesture
            .set(gesture)
            .map_err(|_| ErrorCode::StaleHandle)?;
        Ok(entry.clone())
    }
    pub(crate) fn note_swipe(&self, gesture: ViewportGesture) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .direction = Some(gesture);
    }

    pub(super) fn for_preview(&self, entry: Arc<Entry>) -> Self {
        Self {
            state: Arc::new(Mutex::new(WindowCache {
                entries: vec![entry],
                ..Default::default()
            })),
            offline: true,
        }
    }

    // Release an unfinished guest probe before the plugin returns its
    // foreground playback context. Keep already published public bytes.
    pub(crate) fn yield_to_playback(&self) {
        let entries = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .clone();
        for entry in entries {
            if entry.frame.get().is_none() {
                entry.cancel.cancel();
            }
        }
    }

    pub(super) fn clear(&self) {
        let old = std::mem::take(&mut *self.state.lock().unwrap_or_else(|e| e.into_inner()));
        for entry in old.entries {
            entry.cancel.cancel();
        }
    }

    // Active handles only cross the one handoff needed by the next resolve.
    // Retained bytes are never visible to readers without a new matching hint.
    pub(super) fn advance(&self, generation: Generation) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state
            .context
            .is_some_and(|context| context != generation.context)
        {
            state.recent.clear();
            state.direction = None;
        }
        state.context = Some(generation.context);
        state.entries.retain(|e| {
            let keep = generation.context == e.generation.context
                && generation
                    .media
                    .0
                    .checked_sub(e.generation.media.0)
                    .is_some_and(|n| n <= 1);
            if !keep {
                e.cancel.cancel();
            }
            keep
        });
    }

    pub(crate) fn replace(
        grant: &NetworkGrant,
        ledger: &Ledger,
        io: &IoPool,
        (videos, swipe_targets): Targets<'_>,
        generation: Generation,
        cancel: &HttpCancel,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        let Some(cache) = grant.videos() else { return };
        if videos.is_empty() {
            cache.clear();
            return;
        }
        let mut candidates = Vec::new();
        for (index, video) in videos.iter().take(2).enumerate() {
            if video.origin_grant.is_some() || !video.headers.iter().all(public_header) {
                continue;
            }
            let Ok((authority, url)) = grant.request_normalized(
                &video.url,
                TransportKind::Http,
                None,
                Activity::default(),
            ) else {
                continue;
            };
            if url.scheme() != "https" || authority.check_credentials(&url, &video.headers).is_err()
            {
                continue;
            }
            let Ok(token) = cancel.child() else { return };
            let Ok(id) = crate::instance::next_id() else {
                continue;
            };
            let entry = Arc::new(Entry {
                id: Id(id),
                notified: OnceLock::new(),
                direction: swipe_targets
                    .iter()
                    .find_map(|(&g, &i)| (usize::from(i) == index).then_some(g)),
                gesture: OnceLock::new(),
                frame: OnceLock::new(),
                url,
                headers: video.headers.clone(),
                generation,
                cancel: token,
                ready: OnceLock::new(),
            });
            candidates.push((index, entry, authority));
        }
        let mut jobs = Vec::new();
        let (old, reused) = {
            let mut state = cache.state.lock().unwrap_or_else(|e| e.into_inner());
            let old = state.retire(generation.context);
            let preferred = state
                .direction
                .and_then(|g| swipe_targets.get(&g).copied())
                .unwrap_or(0);
            log::debug!(
                "video preload requested count={} gen={} priority={preferred}",
                videos.len(),
                generation.media.0
            );
            candidates.sort_by_key(|(index, _, _)| *index != usize::from(preferred));
            for (index, entry, authority) in candidates {
                if state
                    .entries
                    .iter()
                    .any(|e| e.url == entry.url && e.headers == entry.headers)
                {
                    continue;
                }
                if let Some(prefix) = state.reuse(&entry.url, &entry.headers) {
                    log::debug!("video preload reused index={index} bytes={}", prefix.len());
                    let _ = entry.ready.set(prefix);
                } else {
                    jobs.push((entry.clone(), authority));
                }
                state.entries.push(entry);
            }
            if let [first, _] = state.entries.as_slice()
                && first.direction.is_some()
                && first.direction == state.direction
            {
                state.secondary_after = Some(Instant::now() + DIRECTION_LEAD);
            }
            // Evict only after matching both candidates: the oldest retained
            // prefix may be exactly the one requested on a reversal.
            state.recent.truncate(RECENT);
            (old, state.entries.len() > jobs.len())
        };
        for entry in old {
            entry.cancel.cancel();
        }
        if reused && let Some(wake) = &wake {
            wake();
        }
        if jobs.is_empty() {
            return;
        }
        // Isolate speculative range reads from control requests and the
        // foreground stream. One job per list, in preferred direction order.
        let ledger = ledger.clone();
        let owner = grant.owner().to_owned();
        let pending: Vec<_> = jobs.iter().map(|(e, _)| e.cancel.clone()).collect();
        let job = Box::new(move || {
            for (item, authority) in jobs {
                if item.cancel.is_cancelled() {
                    continue;
                }
                if let Err(err) = fetch(&item, authority, &owner, &ledger, wake.as_deref()) {
                    item.cancel.cancel();
                    log::debug!("video preload failed code={err:?}");
                    if let Some(wake) = &wake {
                        wake();
                    }
                }
            }
        });
        if io.preload.submit(grant.owner(), job).is_err() {
            for token in pending {
                token.cancel();
            }
        }
    }

    fn matching(&self, url: &Url, headers: &Headers) -> Option<(Arc<Prefix>, HttpCancel)> {
        if !headers
            .iter()
            .all(|h| h.0.eq_ignore_ascii_case("range") || public_header(h))
        {
            return None;
        }
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entries = &state.entries;
        let entry = entries.iter().find(|e| {
            (!self.offline || !e.cancel.is_cancelled())
                && e.url == *url
                && identity_headers(&e.headers).eq(identity_headers(headers))
        })?;
        let prefix = entry.ready.get()?;
        (Instant::now() < prefix.expires).then(|| (prefix.clone(), entry.cancel.clone()))
    }

    pub(super) fn lookup(&self, request: &RawRequest) -> Option<(VideoSlice, Headers)> {
        let range = raw::unique_strict_header(&request.headers, "range").ok()??;
        let spec = ByteRangeSpec::parse(range).ok()?;
        let (prefix, cancel) = self.matching(&request.url, &request.headers)?;
        if request
            .cookies
            .as_ref()
            .is_some_and(|jar| jar.header(&request.url).is_some())
        {
            return None;
        }
        let range = spec.resolve(Some(prefix.total)).ok()?;
        let len = range.len?;
        let position = usize::try_from(range.offset).ok()?;
        let end = usize::try_from(range.offset.checked_add(len)?).ok()?;
        if !prefix.covers(end, self.offline.then_some(&cancel)) {
            return None;
        }
        let mut headers = prefix.headers.clone();
        headers.push(("content-range".into(), range.content_range()?));
        headers.push(("content-length".into(), len.to_string()));
        log::debug!("video preload hit offset={position} bytes={len}");
        Some((
            VideoSlice {
                prefix,
                position,
                end,
            },
            headers,
        ))
    }
}

impl super::RequestGrant {
    // Only a hint for sizing the first DirectHttp probe. The actual GET must
    // still match the full request, cookie jar and live grant in raw::open.
    pub(crate) fn video_probe_len(&self, url: &Url, headers: &Headers) -> Option<u64> {
        Some(self.videos()?.matching(url, headers)?.0.len() as u64)
    }
}

fn public_header((name, value): &(String, String)) -> bool {
    ["user-agent", "accept", "referer", "origin"]
        .iter()
        .any(|allowed| name.eq_ignore_ascii_case(allowed))
        || name.eq_ignore_ascii_case("accept-encoding") && value.eq_ignore_ascii_case("identity")
}

fn identity_headers(headers: &Headers) -> impl Iterator<Item = &(String, String)> {
    headers.iter().filter(|(name, _)| {
        !name.eq_ignore_ascii_case("range") && !name.eq_ignore_ascii_case("accept-encoding")
    })
}

fn fetch(
    entry: &Entry,
    grant: Arc<super::RequestGrant>,
    owner: &str,
    ledger: &Ledger,
    wake: Option<&(dyn Fn() + Send + Sync)>,
) -> Result<(), ErrorCode> {
    let _job = ledger.reserve(
        owner,
        &[
            (Resource::Task, 1),
            (Resource::Http, 1),
            (Resource::ControlHttp, 1),
        ],
    )?;
    let memory = ledger.reserve(owner, &[(Resource::HostBytes, (PREFIX + 65536) as u64)])?;
    let mut headers = entry.headers.clone();
    headers.push(("Range".into(), format!("bytes=0-{}", PREFIX - 1)));
    let deadline = Instant::now() + TIMEOUT;
    let mut state = raw::open(
        RawRequest {
            method: "GET".into(),
            url: entry.url.clone(),
            headers,
            follow_redirects: false,
            timeout: TIMEOUT,
            cookies: None,
        },
        None,
        false,
        grant,
        entry.cancel.clone(),
    )?;
    let RawState::Response(response) = &state else {
        return Err(ErrorCode::BadState);
    };
    let headers = &response.headers;
    if response.status != 206
        || raw::unique_header(headers, "content-encoding")?
            .is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
        || headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
    {
        return Err(ErrorCode::Unsupported);
    }
    let (start, count, total) = raw::content_range(
        raw::unique_header(headers, "content-range")?.ok_or(ErrorCode::RangeInvalid)?,
    )?;
    let total = total.ok_or(ErrorCode::RangeInvalid)?;
    if start != 0
        || count != total.min(PREFIX as u64)
        || raw::content_length(headers)?.is_some_and(|n| n != count)
    {
        return Err(ErrorCode::RangeInvalid);
    }
    let ttl = cache_lifetime(headers)?;
    let expires = Instant::now() + ttl;
    let headers = headers
        .iter()
        .filter(|(k, _)| {
            ["content-type", "etag", "last-modified", "accept-ranges"]
                .iter()
                .any(|name| k.eq_ignore_ascii_case(name))
        })
        .cloned()
        .collect();
    let prefix = Arc::new(Prefix {
        preview: OnceLock::new(),
        bytes: Mutex::new(Vec::with_capacity(count as usize)),
        progress: std::sync::Condvar::new(),
        total,
        headers,
        expires,
        _memory: memory,
    });
    let mut buffer = vec![0; 65536];
    let mut offset = 0;
    while offset < count as usize {
        let limit = (count as usize - offset).min(buffer.len());
        let n = state.read(&mut buffer[..limit], deadline)?;
        if n == 0 {
            return Err(ErrorCode::RangeInvalid);
        }
        offset += n;
        if offset == count as usize && state.read(&mut [0], deadline)? != 0 {
            return Err(ErrorCode::RangeInvalid);
        }
        if entry.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        prefix
            .bytes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(&buffer[..n]);
        prefix.progress.notify_all();
        if (offset >= HEAD || offset == count as usize) && entry.ready.get().is_none() {
            log::debug!("video preload head bytes={offset}");
            let _ = entry.ready.set(prefix.clone());
            if let Some(wake) = wake {
                wake();
            }
        }
    }
    log::debug!("video preload ready bytes={offset}");
    Ok(())
}

fn cache_lifetime(headers: &Headers) -> Result<Duration, ErrorCode> {
    let age = raw::unique_header(headers, "age")?
        .map(|n| n.parse::<u64>().unwrap_or(u64::MAX))
        .unwrap_or(0);
    let mut ttl = TTL;
    for (_, directives) in headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("cache-control"))
    {
        for directive in directives.split(',') {
            let (key, value) = directive
                .trim()
                .split_once('=')
                .unwrap_or((directive.trim(), ""));
            let key = key.trim();
            if ["no-cache", "no-store", "private"]
                .iter()
                .any(|k| key.eq_ignore_ascii_case(k))
            {
                return Err(ErrorCode::Unsupported);
            }
            if key.eq_ignore_ascii_case("max-age") {
                ttl = ttl.min(Duration::from_secs(
                    value
                        .trim()
                        .parse::<u64>()
                        .unwrap_or_default()
                        .saturating_sub(age),
                ));
            }
        }
    }
    if ttl.is_zero() {
        return Err(ErrorCode::Unsupported);
    }
    Ok(ttl)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        network::{cookies::CookieJar, raw::Cookies},
        stream::{reader::Reader, remote::RemoteFactory},
    };
    use iris_api::v2::{Capability, HostCommand, Id, NetworkDeclaration};
    use std::collections::BTreeSet;

    fn window() -> NetworkGrant {
        NetworkGrant::new(
            "video-test".into(),
            BTreeSet::from([Capability::NetHttp]),
            NetworkDeclaration {
                net_public: true,
                ..Default::default()
            },
            &Ledger::default(),
        )
        .unwrap()
        .for_video_window()
    }

    fn cached(grant: &NetworkGrant, expires: Instant) -> RawRequest {
        let url = Url::parse("https://cdn.example/movie.mp4").unwrap();
        let entry = Entry {
            id: Id(42),
            direction: None,
            notified: OnceLock::new(),
            gesture: OnceLock::new(),
            frame: OnceLock::new(),
            url: url.clone(),
            headers: vec![],
            generation: Generation::default(),
            cancel: HttpCancel::default(),
            ready: OnceLock::from(Arc::new(Prefix {
                preview: OnceLock::new(),
                bytes: Mutex::new(b"abcdefgh".to_vec()),
                progress: Default::default(),
                total: 42,
                headers: vec![],
                expires,
                _memory: Ledger::default()
                    .reserve(grant.owner(), &[(Resource::HostBytes, 8)])
                    .unwrap(),
            })),
        };
        grant
            .videos()
            .unwrap()
            .state
            .lock()
            .unwrap()
            .entries
            .push(Arc::new(entry));
        RawRequest {
            url,
            method: "GET".into(),
            headers: vec![("Range".into(), "bytes=1-4".into())],
            timeout: TIMEOUT,
            follow_redirects: true,
            cookies: None,
        }
    }

    #[test]
    fn directional_lists_must_assign_each_index_once_to_a_vertical_swipe() {
        use ViewportGesture::{SwipeDown, SwipeLeft, SwipeUp};
        let video = RemoteResource {
            url: "https://cdn.example/media".into(),
            origin_grant: None,
            headers: vec![],
        };
        let validate = |targets: &[(ViewportGesture, u8)]| {
            crate::validation::command(&HostCommand::PreloadVideos {
                videos: vec![
                    video.clone(),
                    RemoteResource {
                        url: "https://cdn.example/other".into(),
                        ..video.clone()
                    },
                ],
                swipe_targets: targets.iter().copied().collect(),
            })
        };
        assert!(validate(&[]).is_ok());
        assert!(validate(&[(SwipeDown, 1), (SwipeUp, 0)]).is_ok());
        for invalid in [
            [(SwipeUp, 0), (SwipeDown, 0)],
            [(SwipeUp, 0), (SwipeUp, 1)],
            [(SwipeUp, 0), (SwipeLeft, 1)],
            [(SwipeUp, 0), (SwipeDown, 2)],
        ] {
            assert_eq!(validate(&invalid), Err(ErrorCode::InvalidArgument));
        }
    }

    #[test]
    fn reversal_reuses_complete_bytes_before_eviction_and_issues_fresh_handles() {
        use ViewportGesture::{SwipeDown, SwipeUp};
        let grant = window();
        let cache = grant.videos().unwrap();
        let gen0 = Generation::default();
        cache.advance(gen0);
        let request = cached(&grant, Instant::now() + TTL);
        let previous = cache.state.lock().unwrap().entries[0].clone();
        let prefix = previous.ready.get().unwrap();
        assert!(previous.bytes(false).unwrap().1);
        assert!(!prefix.covers(9, None));
        assert!(prefix.covers(8, None));
        prefix.bytes.lock().unwrap().resize(42, 0);
        assert!(!previous.bytes(true).unwrap().1);
        let mut earlier = request.url.clone();
        earlier.set_path("/earlier.mp4");
        {
            let mut state = cache.state.lock().unwrap();
            for n in 0..RECENT - 1 {
                let mut url = request.url.clone();
                url.set_path(&format!("/other-{n}.mp4"));
                state.recent.push_back((url, vec![], prefix.clone()));
            }
            state
                .recent
                .push_back((earlier.clone(), vec![], prefix.clone()));
            assert!(
                state
                    .reuse(&earlier, &vec![("Origin".into(), "other".into())])
                    .is_none()
            );
        }
        let resource = |url: &Url| RemoteResource {
            url: url.to_string(),
            headers: vec![],
            origin_grant: None,
        };
        let videos = [resource(&request.url), resource(&earlier)];
        let directions = std::collections::BTreeMap::from([(SwipeUp, 0), (SwipeDown, 1)]);
        let generation = Generation {
            media: Id(1),
            ..gen0
        };
        let ledger = Ledger::default();
        let io = IoPool::new().unwrap();
        let cancel = HttpCancel::default();
        cache.note_swipe(SwipeDown);
        cache.advance(generation);
        let replace = |list: &[RemoteResource]| {
            VideoPreloads::replace(
                &grant,
                &ledger,
                &io,
                (list, &directions),
                generation,
                &cancel,
                None,
            )
        };
        replace(&videos);
        assert!(previous.cancel.is_cancelled());
        assert!(cache.notifications(gen0, Instant::now()).is_empty());
        let deadline = cache.notification_deadline(generation).unwrap();
        let notices = cache.notifications(generation, deadline - DIRECTION_LEAD);
        assert_eq!(notices.len(), 1);
        assert!(!cache.expedite(gen0, SwipeUp));
        assert!(!cache.expedite(generation, SwipeDown));
        assert!(cache.expedite(generation, SwipeUp));
        assert!(!cache.expedite(generation, SwipeUp));
        assert_eq!(
            cache
                .notifications(generation, deadline - DIRECTION_LEAD)
                .len(),
            1
        );
        assert!(cache.notification_deadline(generation).is_none());
        let (first, video) = &notices[0];
        assert_eq!(video.url, earlier.as_str());
        assert!(cache.claim(*first, generation, SwipeUp).is_err());
        let fresh = cache.claim(*first, generation, SwipeDown).unwrap();
        assert!(Arc::ptr_eq(fresh.ready.get().unwrap(), prefix));
        assert!(!Arc::ptr_eq(&fresh, &previous));
        assert!(fresh.preview_bytes().is_some());
        assert!(cache.frame(generation, SwipeDown).is_none());
        let identity = |input: &[u8]| {
            Some(GuestPreview {
                resource: "clip.mp4".into(),
                size: None,
                version: Id(1),
                expires: None,
                transports: vec![Capability::NetHttp],
                digest: blake3::hash(input),
            })
        };
        fresh.publish(
            iris_core::player::PreviewFrame {
                width: 1,
                height: 1,
                stride: 4,
                bgra: vec![1, 2, 3, 255],
            },
            ledger
                .reserve(grant.owner(), &[(Resource::HostBytes, 4)])
                .unwrap(),
            identity(b"context"),
        );
        let prior = cache.frame(generation, SwipeDown).unwrap().1;
        replace(&videos);
        assert!(cache.frame(generation, SwipeDown).is_none());
        let deadline = cache.notification_deadline(generation).unwrap();
        let (new_id, _) = cache
            .notifications(generation, deadline - DIRECTION_LEAD)
            .remove(0);
        assert_eq!(cache.notifications(generation, deadline).len(), 1);
        assert!(cache.notification_deadline(generation).is_none());
        assert_ne!(new_id, *first);
        let confirmed = cache.claim(new_id, generation, SwipeDown).unwrap();
        assert!(!confirmed.reuse_frame(&None));
        assert!(!confirmed.reuse_frame(&identity(b"changed")));
        assert!(confirmed.reuse_frame(&identity(b"context")));
        assert!(Arc::ptr_eq(
            &prior,
            &cache.frame(generation, SwipeDown).unwrap().1
        ));
        cache.advance(Generation {
            context: Id(1),
            ..generation
        });
        assert!(confirmed.cancel.is_cancelled());
        let state = cache.state.lock().unwrap();
        assert!(state.recent.is_empty() && state.entries.is_empty() && state.direction.is_none());
    }

    #[test]
    fn incomplete_or_expired_ranges_never_enter_history() {
        let grant = window();
        let cache = grant.videos().unwrap();
        cache.advance(Generation::default());
        cached(&grant, Instant::now() + TTL);
        cached(&grant, Instant::now());
        let mut state = cache.state.lock().unwrap();
        state.entries[1]
            .ready
            .get()
            .unwrap()
            .bytes
            .lock()
            .unwrap()
            .resize(42, 0);
        state.retire(Generation::default().context);
        assert!(state.recent.is_empty());
    }

    #[test]
    fn frame_requests_are_one_shot_directional_and_bound_to_the_originating_media() {
        let grant = window();
        let request = cached(&grant, Instant::now() + TTL);
        let cache = grant.videos().unwrap();
        let generation = Generation::default();
        let next = Generation {
            media: Id(1),
            ..generation
        };
        let up = ViewportGesture::SwipeUp;
        let down = ViewportGesture::SwipeDown;
        assert!(cache.claim(Id(42), generation, up).is_err());
        assert!(cache.notifications(next, Instant::now()).is_empty());
        let notices = cache.notifications(generation, Instant::now());
        assert_eq!(notices.len(), 1);
        let (id, video) = &notices[0];
        assert_eq!(video.url, request.url.as_str());
        assert!(cache.notifications(generation, Instant::now()).is_empty());
        assert!(cache.claim(*id, next, up).is_err());
        let entry = cache.claim(*id, generation, up).unwrap();
        assert!(cache.claim(*id, generation, down).is_err());
        assert!(cache.frame(generation, up).is_none());
        entry.publish(
            iris_core::player::PreviewFrame {
                width: 1,
                height: 1,
                stride: 4,
                bgra: vec![1, 2, 3, 255],
            },
            Ledger::default()
                .reserve(grant.owner(), &[(Resource::HostBytes, 4)])
                .unwrap(),
            None,
        );
        cache.yield_to_playback();
        assert_eq!(cache.frame(generation, up).unwrap().1.bgra, [1, 2, 3, 255]);
        assert!(cache.frame(generation, down).is_none());
        assert!(cache.frame(next, up).is_none());
        cache.clear();
        assert!(entry.cancel.is_cancelled());
        assert!(cache.frame(generation, up).is_none());
    }

    #[test]
    fn only_resident_control_ranges_complete_without_a_network_worker() {
        use crate::actor::{Executor, Operation, TaskContext};
        use iris_api::v2::{Role, task::Task};
        let grant = window();
        let request = cached(&grant, Instant::now() + TTL);
        let ledger = Ledger::default();
        let io = IoPool::new().unwrap();
        let executor = crate::network::NetworkExecutor::new_control(
            grant.clone(),
            ledger.clone(),
            BTreeSet::new(),
        )
        .unwrap();
        let prepare = |task| {
            executor
                .prepare(
                    task,
                    &Default::default(),
                    TaskContext {
                        instance_id: Id(1),
                        window: Some(Id(1)),
                        owner: grant.owner().into(),
                        role: Role::Control,
                        generation: Generation::default(),
                        cancel: HttpCancel::default(),
                        ledger: ledger.clone(),
                    },
                )
                .unwrap()
        };
        let start = |range: &str| {
            prepare(Task::HttpStart {
                method: "GET".into(),
                url: request.url.to_string(),
                headers: vec![("Range".into(), range.into())],
                body_handle: None,
                stream_body: false,
                follow_redirects: false,
                timeout_ms: None,
                origin_grant: None,
            })
        };
        let complete = |operation: Operation| {
            let (tx, rx) = std::sync::mpsc::channel();
            operation
                .dispatch(
                    &io,
                    Role::Control,
                    grant.owner(),
                    Box::new(move |result| {
                        tx.send(result).unwrap();
                    }),
                )
                .unwrap();
            rx.try_recv()
                .expect("a resident slice completes at dispatch")
        };
        assert!(matches!(start("bytes=6-9"), Operation::Blocking(_)));
        let mut opened = complete(start("bytes=1-4")).unwrap();
        opened.acknowledge();
        let handle = serde_json::from_value(opened.value["stream_handle"].clone()).unwrap();
        let read = || prepare(Task::HttpRead { handle, len: 2 });
        {
            let result = complete(read()).unwrap();
            assert_eq!(result.blob.as_ref().unwrap().bytes, b"bc");
        }
        let pending = read();
        let pending_open = start("bytes=0-4");
        grant.revoke();
        assert!(matches!(
            complete(pending_open),
            Err(ErrorCode::Denied | ErrorCode::Cancelled)
        ));
        assert!(matches!(
            complete(pending),
            Err(ErrorCode::Denied | ErrorCode::Cancelled)
        ));
    }

    #[test]
    fn opening_media_cancels_the_probe_but_keeps_its_bytes_for_playback() {
        let grant = window();
        let request = cached(&grant, Instant::now() + TTL);
        let cache = grant.videos().unwrap();
        let generation = Generation::default();
        let (id, _) = cache
            .notifications(generation, Instant::now())
            .pop()
            .unwrap();
        let entry = cache
            .claim(id, generation, ViewportGesture::SwipeUp)
            .unwrap();
        let isolated = grant.for_video_preview(entry.clone()).unwrap();
        cache.yield_to_playback();
        assert!(entry.cancel.is_cancelled());
        assert!(entry.bytes(false).is_err());
        assert!(isolated.videos().unwrap().lookup(&request).is_none());
        assert!(cache.lookup(&request).is_some());
    }

    #[test]
    fn preview_guest_cannot_fetch_an_uncached_range_or_another_url() {
        let grant = window();
        let mut request = cached(&grant, Instant::now() + TTL);
        let cache = grant.videos().unwrap();
        let generation = Generation::default();
        let (id, _) = cache
            .notifications(generation, Instant::now())
            .pop()
            .unwrap();
        let entry = cache
            .claim(id, generation, ViewportGesture::SwipeDown)
            .unwrap();
        let offline = grant.for_video_preview(entry).unwrap();
        let open = |request: RawRequest| {
            let authority = offline
                .request(request.url.as_str(), TransportKind::Http, None)
                .unwrap();
            raw::open(request, None, false, authority, HttpCancel::default())
        };
        let mut response = open(request.clone()).unwrap();
        let mut bytes = [0; 4];
        assert_eq!(response.read(&mut bytes, Instant::now() + TIMEOUT), Ok(4));
        assert_eq!(&bytes, b"bcde");
        request.headers[0].1 = "bytes=12-30".into();
        assert!(matches!(open(request.clone()), Err(ErrorCode::Unsupported)));
        request.headers[0].1 = "bytes=1-4".into();
        request.url.set_path("/other.mp4");
        assert!(matches!(open(request), Err(ErrorCode::Unsupported)));
    }

    #[test]
    fn predecode_accepts_only_vertical_swipes_and_authorized_guest_transports() {
        use iris_api::v2::stream::{StreamContext, StreamSource};
        let mut cmd = HostCommand::PredecodeVideo {
            preload_id: Id(1),
            gesture: ViewportGesture::SwipeUp,
            source: None,
        };
        assert!(crate::validation::command(&cmd).is_ok());
        assert!(!cmd.authorized(&BTreeSet::from([Capability::NetHttp])));
        if let HostCommand::PredecodeVideo { gesture, .. } = &mut cmd {
            *gesture = ViewportGesture::DoubleClick;
        }
        assert_eq!(
            crate::validation::command(&cmd),
            Err(ErrorCode::InvalidArgument)
        );
        let build = |transports| HostCommand::PredecodeVideo {
            preload_id: Id(1),
            gesture: ViewportGesture::SwipeDown,
            source: Some(Box::new(StreamSource::RandomAccess {
                resource_id: "episode.mp4".into(),
                size: None,
                context: StreamContext {
                    version: Id(1),
                    blob: Id(9),
                    origin_grants: vec![],
                    transports,
                    expires_unix_ms: None,
                },
            })),
        };
        assert_eq!(
            crate::validation::command(&build(vec![Capability::NetTcp])),
            Err(ErrorCode::Unsupported)
        );
        let cmd = build(vec![Capability::NetHttp]);
        assert_eq!(cmd.blobs(), vec![Id(9)]);
        assert!(crate::validation::command(&cmd).is_ok());
    }

    #[test]
    fn prefix_serves_only_complete_public_ranges_in_its_window() {
        let grant = window();
        let mut request = cached(&grant, Instant::now() + TTL);
        let cache = grant.videos().unwrap();
        assert!(
            grant
                .for_video_window()
                .videos()
                .unwrap()
                .lookup(&request)
                .is_none()
        );
        let (mut slice, headers) = cache.lookup(&request).unwrap();
        assert_eq!(
            raw::unique_header(&headers, "content-range").unwrap(),
            Some("bytes 1-4/42")
        );
        assert_eq!(raw::content_length(&headers).unwrap(), Some(4));
        let mut data = [0; 4];
        assert_eq!(slice.read(&mut data), 4);
        assert_eq!(&data, b"bcde");
        assert_eq!(slice.read(&mut data), 0);
        for name in [
            "Authorization",
            "Cookie",
            "Referer",
            "User-Agent",
            "Range",
            "If-Range",
        ] {
            request.headers.push((name.into(), "different".into()));
            assert!(cache.lookup(&request).is_none());
            request.headers.pop();
        }
        for range in ["bytes=7-8", "bytes=0-", "bytes=0-1,3-4", "bytes=-4"] {
            request.headers[0].1 = range.into();
            assert!(cache.lookup(&request).is_none());
        }
        request.headers[0].1 = "bytes=0-7".into();
        let jar = Arc::new(CookieJar::new(grant.owner(), &Ledger::default()).unwrap());
        jar.receive(
            &request.url,
            &vec![("Set-Cookie".into(), "lang=en; Path=/".into())],
        )
        .unwrap();
        request.cookies = Some(jar);
        assert!(cache.lookup(&request).is_none());
    }

    #[test]
    fn only_one_media_handoff_and_live_authority_permit_reads() {
        let grant = window();
        let cache = grant.videos().unwrap();
        let request = cached(&grant, Instant::now() + TTL);
        cache.advance(Generation {
            media: Id(1),
            ..Default::default()
        });
        let authority = grant
            .request(request.url.as_str(), TransportKind::Http, None)
            .unwrap();
        assert!(cache.lookup(&request).is_some());
        let mut response = raw::open(
            request.clone(),
            None,
            false,
            authority,
            HttpCancel::default(),
        )
        .unwrap();
        cache.advance(Generation {
            media: Id(2),
            ..Default::default()
        });
        assert!(cache.lookup(&request).is_none());
        let request = cached(&grant, Instant::now() + TTL);
        cache.advance(Generation {
            context: Id(1),
            ..Default::default()
        });
        assert!(cache.lookup(&request).is_none());
        let expired = cached(&grant, Instant::now());
        assert!(cache.lookup(&expired).is_none());
        grant.revoke();
        assert!(
            response
                .read(&mut [0; 4], Instant::now() + TIMEOUT)
                .is_err()
        );
    }

    #[test]
    fn direct_http_probe_hands_off_a_prefix_without_truncating_the_movie() {
        let grant = window();
        let req = cached(&grant, Instant::now() + TTL);
        let factory = RemoteFactory::new(grant.clone(), Ledger::default()).unwrap();
        let reader = factory
            .reader(
                &RemoteResource {
                    url: req.url.into(),
                    headers: vec![],
                    origin_grant: None,
                },
                None,
            )
            .unwrap();
        let cancel = HttpCancel::default();
        let probe = reader.probe_and_stash(4, &cancel).unwrap();
        assert_eq!(probe.prefix, b"abcd");
        assert!(!probe.eof);
        grant.videos().unwrap().clear();
        let stream = reader.open_stream(0, None, &cancel).unwrap().unwrap();
        assert_eq!(stream.first, b"abcdefgh");
        assert_eq!(stream.remaining, Some(42));
        assert_eq!(stream.total, Some(42));
        assert!(!stream.eof);
    }

    #[test]
    fn cache_control_and_command_budget_are_enforced() {
        let lifetime = |value: &str| {
            cache_lifetime(&vec![
                ("Cache-Control".into(), value.into()),
                ("Age".into(), "3".into()),
            ])
        };
        for value in [
            "no-store",
            "public, PRIVATE",
            "no-cache",
            "max-age = 0",
            "max-age=2",
        ] {
            assert!(lifetime(value).is_err());
        }
        assert_eq!(lifetime("public, max-age=10"), Ok(Duration::from_secs(7)));
        let mut grants = BTreeSet::from([Capability::MediaSource, Capability::ControlPlayback]);
        let cancel = HostCommand::PreloadVideos {
            videos: vec![],
            swipe_targets: Default::default(),
        };
        assert!(!cancel.authorized(&grants));
        grants.insert(Capability::NetHttp);
        assert!(cancel.authorized(&grants));
        assert!(crate::validation::command(&cancel).is_ok());
        let too_many = HostCommand::PreloadVideos {
            swipe_targets: Default::default(),
            videos: vec![
                RemoteResource {
                    url: "https://cdn.example/video".into(),
                    headers: vec![],
                    origin_grant: None
                };
                3
            ],
        };
        assert_eq!(
            crate::validation::command(&too_many),
            Err(ErrorCode::QuotaExceeded)
        );
    }
}
