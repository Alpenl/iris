//! Optional installation activity and bounded error summaries. Local log files,
//! account credentials and the process session identifier never enter this path.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::channel::oneshot;
use futures::future::{Either, select};
use iris_base::{bounded_json, fs_util, rt::CancelToken};
use iris_core::logging::{self, EventLevel, TelemetryEvent, TelemetrySink};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::json;

const STARTUP_GRACE: Duration = Duration::from_secs(60);
const DAY_SECS: u64 = 86_400;
const BATCH_INTERVAL: Duration = Duration::from_secs(15 * 60);
const MAX_ERROR_KINDS: usize = 32;
const MAX_LOG_ENTRIES: usize = 32;
const MAX_STATE_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TelemetryPolicy {
    Off,
    Activity,
    Diagnostics,
}

type ErrorCounts = BTreeMap<(&'static str, i64), u16>;

#[derive(Clone, Copy)]
struct Diagnostic {
    event: &'static str,
    code: i64,
    level: EventLevel,
    uptime_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadStatus {
    Idle,
    Sending,
    Sent(String),
    Failed,
}

#[derive(Default)]
struct Upload {
    cancel: CancelToken,
    receipt: OnceLock<Option<String>>,
}

/// Only the background job owns the snapshot. Every click receives a new
/// result slot, so a late reply cannot affect a subsequent privacy interval.
pub struct DiagnosticUpload {
    entries: Vec<Diagnostic>,
    upload: Arc<Upload>,
}

impl DiagnosticUpload {
    pub fn send(self) {
        self.send_with(|body, cancel| {
            crate::service::Service::configured()?
                .post("/v1/diagnostics", None, body, cancel)
                .ok()
        });
    }

    fn send_with(mut self, post: impl FnOnce(&[u8], &CancelToken) -> Option<Vec<u8>>) {
        let cancel = &self.upload.cancel;
        if cancel.is_cancelled() {
            return;
        }
        // The logging bus can deliver simultaneous events from different threads.
        self.entries.sort_by_key(|entry| entry.uptime_ms);
        let first = self.entries[0].uptime_ms;
        let entries: Vec<_> = self
            .entries
            .iter()
            .map(|entry| {
                json!({
                    "event": entry.event,
                    "code": entry.code,
                    "level": entry.level,
                    "elapsed_s": ((entry.uptime_ms - first) / 1000).min(86_400),
                })
            })
            .collect();
        let body = json!({
            "version": env!("CARGO_PKG_VERSION"),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "entries": entries,
        });
        let result = serde_json::to_vec(&body)
            .ok()
            .filter(|_| !cancel.is_cancelled())
            .and_then(|bytes| post(&bytes, cancel))
            .and_then(|bytes| parse_receipt(&bytes));
        if !cancel.is_cancelled() {
            let _ = self.upload.receipt.set(result);
        }
    }
}

impl Drop for DiagnosticUpload {
    fn drop(&mut self) {
        // A background task may be dropped without ever being polled.
        let _ = self.upload.receipt.set(None);
    }
}

fn parse_receipt(bytes: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        receipt: String,
    }

    let Reply { receipt } = bounded_json::decode(bytes, 128).ok()?;
    (receipt.len() == 16
        && receipt
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    .then_some(receipt)
}

struct State {
    policy: TelemetryPolicy,
    diagnostics_after_seq: u64,
    errors: ErrorCounts,
    history: VecDeque<Diagnostic>,
    upload: Option<Arc<Upload>>,
    next_attempt: Instant,
    active_day: Option<u64>,
    in_flight: Option<CancelToken>,
    wake: Option<oneshot::Sender<()>>,
}

impl State {
    fn wait_duration(&self, now: Instant, elapsed: Option<Duration>) -> Option<Duration> {
        if self.policy == TelemetryPolicy::Off {
            return None;
        }
        let retry = self.next_attempt.saturating_duration_since(now);
        // Sleep until the next UTC day. The first new diagnostic interrupts
        // this wait, then gets the usual short interval to batch more errors.
        if self.errors.is_empty()
            && let Some(elapsed) = elapsed
            && self.active_day == Some(elapsed.as_secs() / DAY_SECS)
        {
            let remaining = Duration::from_secs(DAY_SECS - elapsed.as_secs() % DAY_SECS);
            return Some(remaining.max(retry));
        }
        Some(STARTUP_GRACE.max(retry))
    }
}

/// One sink per process. The UI changes policy synchronously. Disk and network
/// access are confined to the background executor.
pub struct Telemetry(Mutex<State>);

impl Telemetry {
    pub fn install() -> Arc<Self> {
        static INSTANCE: OnceLock<Arc<Telemetry>> = OnceLock::new();
        INSTANCE
            .get_or_init(|| {
                let sink = Arc::new(Self::new(Instant::now()));
                logging::register_sink(sink.clone());
                sink
            })
            .clone()
    }

    fn new(start: Instant) -> Self {
        Self(Mutex::new(State {
            policy: TelemetryPolicy::Off,
            diagnostics_after_seq: 0,
            errors: ErrorCounts::new(),
            history: VecDeque::new(),
            upload: None,
            next_attempt: start + STARTUP_GRACE,
            active_day: None,
            in_flight: None,
            wake: None,
        }))
    }

    pub fn configure(&self, policy: TelemetryPolicy) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.policy == policy {
            return;
        }
        state.policy = policy;
        // Delivery may lag event creation while the local JSONL file flushes.
        // Never admit an event from a previous or disabled interval.
        state.diagnostics_after_seq = logging::event_sequence();
        state.errors.clear();
        state.history.clear();
        let upload = state.upload.take();
        let pending = state.in_flight.take();
        let wake = state.wake.take();
        drop(state);
        if let Some(upload) = upload {
            upload.cancel.cancel();
        }
        if let Some(cancel) = pending {
            cancel.cancel();
        }
        if let Some(wake) = wake {
            let _ = wake.send(());
        }
    }

    pub fn stop(&self) {
        self.configure(TelemetryPolicy::Off);
    }

    pub fn upload_status(&self) -> UploadStatus {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(upload) = &state.upload else {
            return UploadStatus::Idle;
        };
        match upload.receipt.get() {
            None => UploadStatus::Sending,
            Some(None) => UploadStatus::Failed,
            Some(Some(receipt)) => UploadStatus::Sent(receipt.clone()),
        }
    }

    /// Capture only what existed when the user asked to send diagnostics.
    pub fn begin_upload(&self) -> Option<DiagnosticUpload> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.policy != TelemetryPolicy::Diagnostics
            || state.history.is_empty()
            || state
                .upload
                .as_ref()
                .is_some_and(|job| job.receipt.get().is_none())
        {
            return None;
        }
        let upload = Arc::new(Upload::default());
        state.upload = Some(upload.clone());
        Some(DiagnosticUpload {
            entries: state.history.iter().copied().collect(),
            upload,
        })
    }

    /// Run on the background executor. Arm the wakeup under the same lock
    /// as the deadline decision so policy changes and errors cannot be lost.
    pub async fn run<F: Future<Output = ()>>(&self, delay: impl Fn(Duration) -> F) {
        loop {
            let (wake, changed) = oneshot::channel();
            let wait = {
                let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
                state.wake = Some(wake);
                state.wait_duration(
                    Instant::now(),
                    SystemTime::now().duration_since(UNIX_EPOCH).ok(),
                )
            };
            let Some(wait) = wait else {
                let _ = changed.await;
                continue;
            };
            if let Either::Right(_) = select(changed, std::pin::pin!(delay(wait))).await {
                self.tick();
            }
        }
    }

    fn tick(&self) {
        let (Some(service), Some(dir), Ok(elapsed)) = (
            crate::service::Service::configured(),
            fs_util::data_dir(),
            SystemTime::now().duration_since(UNIX_EPOCH),
        ) else {
            return;
        };
        self.run_due(
            Instant::now(),
            elapsed.as_secs() / DAY_SECS,
            &dir,
            |payload, cancel| service.post("/v1/telemetry", None, payload, cancel).is_ok(),
        );
    }

    fn run_due(
        &self,
        now: Instant,
        day: u64,
        dir: &Path,
        post: impl FnOnce(&[u8], &CancelToken) -> bool,
    ) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.policy == TelemetryPolicy::Off
            || state.in_flight.is_some()
            || now < state.next_attempt
            || (state.active_day == Some(day) && state.errors.is_empty())
        {
            return;
        }
        let cancel = CancelToken::new();
        state.in_flight = Some(cancel.clone());
        state.next_attempt = now + BATCH_INTERVAL;
        // Best effort only. Never replay an ambiguous failure or queue diagnostics on disk.
        let errors = std::mem::take(&mut state.errors);
        drop(state);

        let activity_only = errors.is_empty();
        let active = report(dir, day, errors, &cancel, post).is_ok();
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state
            .in_flight
            .take_if(|job| job.same_token(&cancel))
            .is_some()
            && active
        {
            state.active_day = Some(day);
            if activity_only {
                // Let the first error after today's heartbeat go on the next tick.
                state.next_attempt = now;
            }
        }
    }
}

impl TelemetrySink for Telemetry {
    fn record(&self, event: &TelemetryEvent) {
        if !matches!(event.level, EventLevel::Error | EventLevel::Warn) {
            return;
        }
        // A panic hook can run anywhere, including inside this sink.
        let Ok(mut state) = self.0.try_lock() else {
            return;
        };
        if state.policy != TelemetryPolicy::Diagnostics || event.seq <= state.diagnostics_after_seq
        {
            return;
        }
        // Only static host events and allowlisted libmpv or HTTP status codes.
        // Never forward an event envelope, text, or arbitrary JSON fields.
        let code = match (event.category, event.event) {
            ("player", "media_error") => event
                .fields
                .get("code")
                .and_then(serde_json::Value::as_i64)
                .filter(|code| (-20..=-1).contains(code))
                .unwrap_or(0),
            ("stream", "upstream_open_failed") => event
                .fields
                .get("status")
                .and_then(serde_json::Value::as_i64)
                .filter(|code| (100..=599).contains(code))
                .unwrap_or(0),
            ("app", "panic")
            | ("player", "decode_fallback")
            | (
                "video",
                "device_lost" | "surface_rebuild" | "frame_error" | "cgl_lock_failed"
                | "cgl_context_failed" | "skip_frame_error",
            )
            | ("stream", "upstream_resume_failed" | "upstream_read_failed" | "relay_error")
            | ("plugin", "quarantine") => 0,
            _ => return,
        };
        if state.history.len() == MAX_LOG_ENTRIES {
            state.history.pop_front();
        }
        state.history.push_back(Diagnostic {
            event: event.event,
            code,
            level: event.level,
            uptime_ms: event.uptime_ms,
        });
        let key = (event.event, code);
        let first = state.errors.is_empty();
        if state.errors.len() < MAX_ERROR_KINDS || state.errors.contains_key(&key) {
            let count = state.errors.entry(key).or_default();
            *count = count.saturating_add(1);
        }
        if first
            && state.active_day.is_some()
            && let Some(wake) = state.wake.take()
        {
            drop(state);
            let _ = wake.send(());
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Installation {
    installation_id: String,
    last_day: u64,
}

fn save_installation(
    path: &Path,
    bytes: &[u8],
    original: Option<&[u8]>,
    cancel: &CancelToken,
) -> std::io::Result<()> {
    // The profile can change while creating an ID or awaiting the server.
    fs_util::atomic_write_private_checked(path, bytes, || {
        if cancel.is_cancelled()
            || fs_util::read_regular_file_bounded(path, MAX_STATE_BYTES)?.as_deref() != original
        {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        Ok(())
    })
    .map(drop)
}

fn report(
    dir: &Path,
    day: u64,
    errors: ErrorCounts,
    cancel: &CancelToken,
    post: impl FnOnce(&[u8], &CancelToken) -> bool,
) -> anyhow::Result<()> {
    anyhow::ensure!(!cancel.is_cancelled());
    // A dedicated lock also serializes first use by independent app processes.
    let _lock = fs_util::lock_file(&dir.join("telemetry.lock"))?;
    let path = dir.join("telemetry.json");
    let mut original = fs_util::read_regular_file_bounded(&path, MAX_STATE_BYTES)?;
    let mut installation = match original.as_deref() {
        Some(bytes) => {
            let saved: Installation = bounded_json::decode(bytes, MAX_STATE_BYTES)?;
            anyhow::ensure!(
                saved.installation_id.len() == 32
                    && saved
                        .installation_id
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            );
            saved
        }
        None => {
            let mut bytes = [0_u8; 16];
            SystemRandom::new()
                .fill(&mut bytes)
                .map_err(|_| anyhow::anyhow!("randomness unavailable"))?;
            let fresh = Installation {
                installation_id: format!("{:032x}", u128::from_be_bytes(bytes)),
                last_day: 0,
            };
            anyhow::ensure!(!cancel.is_cancelled());
            let bytes = serde_json::to_vec(&fresh)?;
            save_installation(&path, &bytes, None, cancel)?;
            original = Some(bytes);
            fresh
        }
    };
    if installation.last_day == day && errors.is_empty() {
        return Ok(());
    }
    let errors: Vec<_> = errors
        .into_iter()
        .map(|((event, code), count)| json!({ "event": event, "code": code, "count": count }))
        .collect();
    let body = serde_json::to_vec(&json!({
        "installation_id": installation.installation_id,
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "errors": errors,
    }))?;
    anyhow::ensure!(!cancel.is_cancelled());
    if !post(&body, cancel) || cancel.is_cancelled() {
        anyhow::bail!("telemetry submission not completed");
    }
    if installation.last_day != day {
        installation.last_day = day;
        save_installation(
            &path,
            &serde_json::to_vec(&installation)?,
            original.as_deref(),
            cancel,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::fs;

    fn profile(test: impl FnOnce(&Path, &Telemetry, Instant)) {
        let mut salt = [0; 8];
        SystemRandom::new().fill(&mut salt).unwrap();
        let dir = std::env::temp_dir().join(format!("iris-telemetry-{}", u64::from_be_bytes(salt)));
        fs::create_dir(&dir).unwrap();
        let start = Instant::now();
        let sink = Telemetry::new(start);
        test(&dir, &sink, start + STARTUP_GRACE);
        fs::remove_dir_all(dir).unwrap();
    }

    fn media_error() -> TelemetryEvent {
        TelemetryEvent {
            schema: 1,
            ts_ms: 100,
            uptime_ms: 10,
            session_id: "never-remote".into(),
            seq: logging::event_sequence() + 1,
            version: "secret",
            os: "secret",
            arch: "secret",
            level: EventLevel::Error,
            category: "player",
            event: "media_error",
            fields: json!({"code": -13, "error": "/Users/alice/movie", "url": "https://private/?token=secret"}),
        }
    }

    fn unexpected(_: &[u8], _: &CancelToken) -> bool {
        panic!("unexpected submission")
    }

    #[test]
    fn production_logging_to_telemetry() {
        // Logging installs a global panic hook and process-lifetime observers.
        // Run the actual pipeline in a child with private log destinations.
        const WORKER: &str = "IRIS_TEST_TELEMETRY_LOG_DIR";
        let Some(dir) = std::env::var_os(WORKER) else {
            profile(|dir, _, _| {
                let (_, test) = concat!(module_path!(), "::production_logging_to_telemetry")
                    .split_once("::")
                    .unwrap();
                let result = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", test, "--nocapture"])
                    .env(WORKER, dir)
                    .env("IRIS_LOG", dir.join("iris.log"))
                    .env("IRIS_EVENTS_LOG", dir.join("events.jsonl"))
                    .output()
                    .unwrap();
                assert!(
                    result.status.success() && dir.join("telemetry.json").is_file(),
                    "{} {}",
                    String::from_utf8_lossy(&result.stdout),
                    String::from_utf8_lossy(&result.stderr)
                );
            });
            return;
        };
        let dir = Path::new(&dir);
        assert!(dir.starts_with(std::env::temp_dir()));
        assert!(
            dir.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("iris-telemetry-")
        );
        assert_eq!(logging::log_path(), Some(dir.join("iris.log")));
        assert_eq!(logging::events_log_path(), Some(dir.join("events.jsonl")));
        logging::init();

        // Reproduce the user enabling diagnostics while an earlier observer
        // still handles an event that occurred with diagnostics disabled.
        struct EnableDuringDelivery;
        impl TelemetrySink for EnableDuringDelivery {
            fn record(&self, event: &TelemetryEvent) {
                if event.event == "decode_fallback" {
                    Telemetry::install().configure(TelemetryPolicy::Diagnostics);
                }
            }
        }
        logging::register_sink(Arc::new(EnableDuringDelivery));
        let sink = Telemetry::install();
        assert!(Arc::ptr_eq(&sink, &Telemetry::install()));
        sink.configure(TelemetryPolicy::Activity);
        logging::event_kv(EventLevel::Warn, "player", "decode_fallback", &[]);
        assert!(sink.begin_upload().is_none());

        // Trigger the production panic hook, followed by both host event APIs.
        assert!(std::panic::catch_unwind(|| panic!("local diagnostic only")).is_err());
        let stream = logging::event(
            EventLevel::Warn,
            "stream",
            "upstream_open_failed",
            json!({"host":"private.example","status":403,"token":"never-forward","offset":42}),
        );
        assert_eq!(stream.fields["token"], "<redacted>");
        let plugin = logging::event_kv(
            EventLevel::Warn,
            "plugin",
            "quarantine",
            &[("plugin", "private.plugin"), ("commands", "local")],
        );
        logging::flush();
        let lines = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        let panic = lines
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|event| event["event"] == "panic")
            .unwrap();
        let first = panic["uptime_ms"].as_u64().unwrap();
        assert_eq!(panic["fields"]["message"], "local diagnostic only");
        assert!(!lines.contains("never-forward"));
        let due = Instant::now() + STARTUP_GRACE;
        sink.run_due(due, 7, dir, |bytes, _| {
            let body: Value = serde_json::from_slice(bytes).unwrap();
            assert_ne!(body["installation_id"], logging::session_id());
            assert_eq!(
                body,
                json!({
                    "installation_id":body["installation_id"],
                    "version":env!("CARGO_PKG_VERSION"),
                    "os":std::env::consts::OS, "arch":std::env::consts::ARCH,
                    "errors":[
                        {"event":"panic","code":0,"count":1},
                        {"event":"quarantine","code":0,"count":1},
                        {"event":"upstream_open_failed","code":403,"count":1}
                    ]
                })
            );
            true
        });
        assert_eq!(sink.0.lock().unwrap().active_day, Some(7));
        sink.begin_upload().unwrap().send_with(|bytes, _| {
            let body: Value = serde_json::from_slice(bytes).unwrap();
            assert_eq!(
                body,
                json!({
                    "version":env!("CARGO_PKG_VERSION"),
                    "os":std::env::consts::OS, "arch":std::env::consts::ARCH,
                    "entries":[
                        {"event":"panic","code":0,"level":"error","elapsed_s":0},
                        {"event":"upstream_open_failed","code":403,"level":"warn",
                         "elapsed_s":(stream.uptime_ms - first) / 1000},
                        {"event":"quarantine","code":0,"level":"warn",
                         "elapsed_s":(plugin.uptime_ms - first) / 1000}
                    ]
                })
            );
            Some(br#"{"receipt":"0123456789abcdef"}"#.to_vec())
        });
        assert!(matches!(sink.upload_status(), UploadStatus::Sent(_)));
        sink.stop();
        logging::event_kv(EventLevel::Error, "video", "frame_error", &[]);
        sink.configure(TelemetryPolicy::Diagnostics);
        assert_eq!(sink.upload_status(), UploadStatus::Idle);
        assert!(sink.begin_upload().is_none());
        sink.run_due(due + BATCH_INTERVAL, 7, dir, unexpected);
        logging::shutdown();
    }

    #[cfg(feature = "devtools")]
    #[test]
    fn desktop_service_roundtrip() {
        let (service, _fixture) = crate::service::test_service();
        profile(|dir, sink, due| {
            sink.configure(TelemetryPolicy::Diagnostics);
            sink.record(&media_error());
            sink.run_due(due, 123, dir, |body, cancel| {
                service.post("/v1/telemetry", None, body, cancel).unwrap();
                true
            });
            assert_eq!(sink.0.lock().unwrap().active_day, Some(123));
            sink.begin_upload()
                .unwrap()
                .send_with(|body, cancel| service.post("/v1/diagnostics", None, body, cancel).ok());
            assert!(matches!(sink.upload_status(), UploadStatus::Sent(_)));
        });
    }

    #[test]
    fn manual_diagnostics_freeze_a_minimal_log_independent_of_daily_counts() {
        profile(|dir, sink, due| {
            sink.configure(TelemetryPolicy::Diagnostics);
            assert!(sink.begin_upload().is_none());
            let mut event = media_error();
            event.uptime_ms = 15_432;
            sink.record(&event);
            event.category = "stream";
            event.event = "upstream_open_failed";
            event.fields = json!({"status": 403, "host":"private.example", "offset":321});
            event.level = EventLevel::Warn;
            event.uptime_ms = 18_445;
            sink.record(&event);
            event.fields["status"] = json!(600);
            event.uptime_ms = u64::MAX;
            sink.record(&event);
            event.event = "not_allowed";
            sink.record(&event);
            let mut posted = false;
            sink.run_due(due, 7, dir, |payload, _| {
                let body: Value = serde_json::from_slice(payload).unwrap();
                assert_eq!(
                    body["errors"],
                    json!([
                        {"event":"media_error","code":-13,"count":1},
                        {"event":"upstream_open_failed","code":0,"count":1},
                        {"event":"upstream_open_failed","code":403,"count":1}
                    ])
                );
                posted = true;
                true
            });
            assert!(posted);
            let job = sink.begin_upload().unwrap();
            assert_eq!(sink.upload_status(), UploadStatus::Sending);
            assert!(sink.begin_upload().is_none());
            sink.record(&media_error());
            job.send_with(|body, _| {
                let body: Value = serde_json::from_slice(body).unwrap();
                assert_eq!(body, json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "os": std::env::consts::OS,
                    "arch": std::env::consts::ARCH,
                    "entries": [
                        {"event":"media_error","code":-13,"level":"error","elapsed_s":0},
                        {"event":"upstream_open_failed","code":403,"level":"warn","elapsed_s":3},
                        {"event":"upstream_open_failed","code":0,"level":"warn","elapsed_s":86400}
                    ]
                }));
                Some(br#"{"receipt":"0123456789abcdef"}"#.to_vec())
            });
            assert_eq!(
                sink.upload_status(),
                UploadStatus::Sent("0123456789abcdef".into())
            );
            sink.stop();
            assert_eq!(sink.upload_status(), UploadStatus::Idle);
        });
    }

    #[test]
    fn manual_log_keeps_last_32_entries_and_rejects_invalid_receipts() {
        let sink = Telemetry::new(Instant::now());
        sink.configure(TelemetryPolicy::Diagnostics);
        let mut event = media_error();
        for index in 0..40 {
            event.uptime_ms = index * 1000;
            event.fields["code"] = json!(if index < 8 { -1 } else { -2 });
            sink.record(&event);
        }
        for invalid in [
            r#"{"receipt":"0123456789ABCDEF"}"#,
            r#"{"receipt":"1234"}"#,
            r#"{"receipt":"0123456789abcdef","message":"text"}"#,
        ] {
            sink.begin_upload().unwrap().send_with(|body, _| {
                let body: Value = serde_json::from_slice(body).unwrap();
                let entries = body["entries"].as_array().unwrap();
                assert_eq!(entries.len(), 32);
                for (n, entry) in entries.iter().enumerate() {
                    assert_eq!(entry["elapsed_s"], n);
                    assert_eq!(entry["code"], -2);
                }
                Some(invalid.as_bytes().to_vec())
            });
            assert_eq!(sink.upload_status(), UploadStatus::Failed);
        }
        drop(sink.begin_upload().unwrap());
        assert_eq!(sink.upload_status(), UploadStatus::Failed);
    }

    #[test]
    fn policy_changes_cancel_manual_upload_and_forget_its_history_and_receipt() {
        let sink = Telemetry::new(Instant::now());
        sink.record(&media_error());
        sink.configure(TelemetryPolicy::Activity);
        sink.record(&media_error());
        assert!(sink.begin_upload().is_none());
        sink.configure(TelemetryPolicy::Diagnostics);
        assert!(sink.begin_upload().is_none());
        sink.record(&media_error());
        let job = sink.begin_upload().unwrap();
        sink.stop();
        job.send_with(|_, _| panic!("cancelled job must not send"));
        sink.configure(TelemetryPolicy::Diagnostics);
        assert!(sink.begin_upload().is_none());
        sink.record(&media_error());
        sink.begin_upload().unwrap().send_with(|_, cancel| {
            sink.configure(TelemetryPolicy::Activity);
            assert!(cancel.is_cancelled());
            sink.configure(TelemetryPolicy::Diagnostics);
            Some(br#"{"receipt":"0123456789abcdef"}"#.to_vec())
        });
        assert_eq!(sink.upload_status(), UploadStatus::Idle);
        assert!(sink.begin_upload().is_none());
    }

    #[test]
    fn delayed_daily_activity_survives_restart_and_opt_out_prevents_io() {
        profile(|dir, sink, due| {
            sink.run_due(due, 7, dir, unexpected);
            sink.configure(TelemetryPolicy::Activity);
            sink.record(&media_error());
            sink.run_due(due - Duration::from_secs(1), 7, dir, unexpected);
            assert!(fs::read_dir(dir).unwrap().next().is_none());
            let mut id = String::new();
            sink.run_due(due, 7, dir, |payload, _| {
                let body: Value = serde_json::from_slice(payload).unwrap();
                assert_eq!(body["errors"], json!([]));
                id = body["installation_id"].as_str().unwrap().to_owned();
                true
            });
            assert_eq!(id.len(), 32);
            sink.run_due(due + BATCH_INTERVAL, 7, dir, unexpected);
            let restart = Telemetry::new(due);
            restart.configure(TelemetryPolicy::Activity);
            restart.run_due(due + STARTUP_GRACE, 7, dir, unexpected);
            let mut sent = false;
            restart.run_due(
                due + STARTUP_GRACE + BATCH_INTERVAL,
                8,
                dir,
                |payload, _| {
                    let body: Value = serde_json::from_slice(payload).unwrap();
                    assert_eq!(body["installation_id"], id);
                    sent = true;
                    true
                },
            );
            assert!(sent);
        });
    }

    #[test]
    fn allowlisted_errors_are_coalesced_and_never_contain_text_or_identifiers() {
        profile(|dir, sink, due| {
            sink.configure(TelemetryPolicy::Diagnostics);
            let mut event = media_error();
            sink.record(&event);
            sink.record(&event);
            event.fields["code"] = json!(31415926);
            sink.record(&event);
            event.category = "plugin";
            event.event = "log";
            sink.record(&event);
            event.event = "media_error";
            sink.record(&event);
            event.event = "quarantine";
            sink.record(&event);
            let mut posts = 0;
            sink.run_due(due, 7, dir, |payload, _| {
                let body: Value = serde_json::from_slice(payload).unwrap();
                assert_eq!(
                    body,
                    json!({
                        "installation_id": body["installation_id"],
                        "version": env!("CARGO_PKG_VERSION"),
                        "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
                        "errors": [
                            {"event":"media_error","code":-13,"count":2},
                            {"event":"media_error","code":0,"count":1},
                            {"event":"quarantine","code":0,"count":1}
                        ],
                    })
                );
                posts += 1;
                false
            });
            sink.run_due(due + Duration::from_secs(2), 7, dir, unexpected);
            sink.run_due(due + BATCH_INTERVAL, 7, dir, |payload, _| {
                let body: Value = serde_json::from_slice(payload).unwrap();
                assert_eq!(body["errors"], json!([]));
                posts += 1;
                true
            });
            assert_eq!(posts, 2);
        });
    }

    #[test]
    fn first_error_follows_heartbeat_promptly_and_further_errors_wait() {
        profile(|dir, sink, due| {
            sink.configure(TelemetryPolicy::Diagnostics);
            let mut posts = 0;
            sink.run_due(due, 7, dir, |_, _| {
                posts += 1;
                true
            });
            let next = due + Duration::from_secs(60);
            sink.record(&media_error());
            sink.run_due(next, 7, dir, |_, _| {
                posts += 1;
                true
            });
            let error = media_error();
            for _ in 0..=u16::MAX {
                sink.record(&error);
            }
            sink.run_due(next + Duration::from_secs(60), 7, dir, unexpected);
            sink.run_due(next + BATCH_INTERVAL, 7, dir, |payload, _| {
                let body: Value = serde_json::from_slice(payload).unwrap();
                assert_eq!(body["errors"][0]["count"], u16::MAX);
                posts += 1;
                true
            });
            assert_eq!(posts, 3);
        });
    }

    #[test]
    fn disabling_drops_buffered_errors_and_cancels_the_in_flight_batch() {
        profile(|dir, sink, due| {
            sink.configure(TelemetryPolicy::Diagnostics);
            sink.record(&media_error());
            sink.configure(TelemetryPolicy::Activity);
            let mut sent = false;
            sink.run_due(due, 7, dir, |payload, cancel| {
                let body: Value = serde_json::from_slice(payload).unwrap();
                assert_eq!(body["errors"], json!([]));
                sink.stop();
                assert!(cancel.is_cancelled());
                sent = true;
                true
            });
            assert!(sent);
            sink.record(&media_error());
            sink.run_due(due + BATCH_INTERVAL, 7, dir, unexpected);
            sink.configure(TelemetryPolicy::Diagnostics);
            let mut retried = false;
            sink.run_due(due + BATCH_INTERVAL, 7, dir, |payload, _| {
                let body: Value = serde_json::from_slice(payload).unwrap();
                assert_eq!(body["errors"], json!([]));
                retried = true;
                true
            });
            assert!(retried);
        });
    }

    #[test]
    fn first_installation_write_respects_cancellation_and_late_profile_changes() {
        profile(|dir, _, _| {
            let path = dir.join("telemetry.json");
            let cancel = CancelToken::new();
            cancel.cancel();
            assert!(save_installation(&path, b"new", None, &cancel).is_err());
            assert!(!path.exists());
            fs::write(&path, "independent").unwrap();
            assert!(save_installation(&path, b"new", None, &CancelToken::new()).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), "independent");
        });
    }

    #[test]
    fn a_late_response_cannot_replace_an_independent_edit() {
        profile(|dir, sink, due| {
            sink.configure(TelemetryPolicy::Activity);
            let path = dir.join("telemetry.json");
            sink.run_due(due, 7, dir, |_, _| {
                fs::write(&path, "changed").unwrap();
                true
            });
            assert_eq!(fs::read_to_string(&path).unwrap(), "changed");
        });
    }

    #[test]
    fn damaged_or_extended_installation_data_blocks_upload_and_overwrite() {
        profile(|dir, sink, due| {
            let path = dir.join("telemetry.json");
            sink.configure(TelemetryPolicy::Diagnostics);
            for (index, bad) in [
                "{",
                r#"{"installation_id":"not-an-id","last_day":0}"#,
                r#"{"installation_id":"1234567890abcdef1234567890abcdef","last_day":0,"future":1}"#,
            ]
            .into_iter()
            .enumerate()
            {
                fs::write(&path, bad).unwrap();
                sink.run_due(due + BATCH_INTERVAL * index as u32, 7, dir, unexpected);
                assert_eq!(fs::read_to_string(&path).unwrap(), bad);
            }
        });
    }
}
