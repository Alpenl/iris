//! Per-plugin bounded diagnostic ring buffer, single-path redacted log/error
//! capture, and live [`Ledger`] quota snapshots.
use crate::ledger::Ledger;
use iris_api::v2::{ErrorCode, LogLevel};
use iris_core::logging;
use std::{
    collections::{BTreeMap, VecDeque},
    fmt::Write as _,
    sync::{Arc, Mutex, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_DIAGNOSTIC_LOGS_PER_PLUGIN: usize = 64;
pub const MAX_DIAGNOSTIC_PLUGINS: usize = 64;
const MAX_DIAGNOSTIC_MESSAGE_BYTES: usize = 512;

/// Origin category of a recorded plugin diagnostic entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticSource {
    GuestLog,
    HostError,
    QuotaDenied,
    Lifecycle,
}

impl DiagnosticSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::GuestLog => "Plugin Log",
            Self::HostError => "Host Error",
            Self::QuotaDenied => "Quota Denied",
            Self::Lifecycle => "Lifecycle",
        }
    }
}

pub(crate) const fn error_code_display(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::InvalidArgument => "Invalid argument",
        ErrorCode::Denied => "Permission denied",
        ErrorCode::QuotaExceeded => "Quota exceeded",
        ErrorCode::Backpressure => "Backpressure limit reached",
        ErrorCode::Cancelled => "Cancelled",
        ErrorCode::Timeout => "Timed out",
        ErrorCode::StaleHandle => "Stale handle",
        ErrorCode::Unsupported => "Unsupported operation",
        ErrorCode::IoError => "I/O error",
        ErrorCode::AuthFailed => "Authentication failed",
        ErrorCode::RangeInvalid => "Invalid byte range",
        ErrorCode::BadState => "Invalid state",
        ErrorCode::Internal => "Internal error",
        ErrorCode::OutOfWindow => "Out of window",
    }
}

const fn quota_report_label(name: &'static str) -> &'static str {
    match name.as_bytes() {
        b"Wasm \xe5\x86\x85\xe5\xad\x98" => "Wasm Memory",
        b"\xe5\xae\xbf\xe4\xb8\xbb\xe5\x86\x85\xe5\xad\x98" => "Host Memory",
        b"\xe4\xb8\xb4\xe6\x97\xb6\xe7\xa3\x81\xe7\x9b\x98" => "Temp Disk",
        b"\xe5\x8f\xa0\xe5\xb1\x82\xe5\x86\x85\xe5\xad\x98" => "Overlay Memory",
        b"\xe6\x8e\xa7\xe5\x88\xb6\xe5\xae\x9e\xe4\xbe\x8b" => "Control Instances",
        b"\xe6\xb5\x81\xe5\xae\x9e\xe4\xbe\x8b" => "Stream Instances",
        b"\xe5\xbc\x82\xe6\xad\xa5\xe4\xbb\xbb\xe5\x8a\xa1" => "Async Tasks",
        b"\xe6\xb4\xbb\xe8\xb7\x83\xe5\x8f\xa5\xe6\x9f\x84" => "Active Handles",
        b"HTTP \xe8\xbf\x9e\xe6\x8e\xa5" => "HTTP Connections",
        b"\xe6\x8e\xa7\xe5\x88\xb6 HTTP" => "Control HTTP",
        b"WebSocket" => "WebSocket",
        b"TCP \xe8\xbf\x9e\xe6\x8e\xa5" => "TCP Connections",
        b"\xe6\xb5\x81\xe8\xaf\xbb\xe5\x8f\x96" => "Stream Reads",
        b"\xe6\x96\x87\xe4\xbb\xb6\xe6\xa0\xa1\xe9\xaa\x8c" => "File Hashing",
        b"DNS \xe8\xa7\xa3\xe6\x9e\x90" => "DNS Lookups",
        b"\xe8\xae\xa4\xe8\xaf\x81\xe5\x9b\x9e\xe8\xb0\x83" => "Auth Callbacks",
        b"\xe6\x92\xad\xe6\x94\xbe\xe4\xbc\x9a\xe8\xaf\x9d" => "Playback Sessions",
        b"\xe6\xb5\x81\xe6\xb8\x85\xe5\x8d\x95\xe6\x9d\xa1\xe7\x9b\xae" => "Stream Entries",
        b"\xe4\xb8\xad\xe7\xbb\xa7\xe7\xba\xbf\xe7\xa8\x8b" => "Relay Workers",
        b"\xe5\xbc\xb9\xe5\xb9\x95/\xe5\x8f\xa0\xe5\xb1\x82\xe6\x9d\xa1\xe6\x95\xb0" => {
            "Overlay Cues"
        }
        b"\xe5\xa4\x96\xe6\x8c\x82\xe8\xbd\xa8\xe9\x81\x93" => "Enhancement Tracks",
        _ => name,
    }
}

/// Single redacted, single-line diagnostic entry kept in a plugin's bounded ring buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginLogEntry {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub level: LogLevel,
    pub source: DiagnosticSource,
    pub code: Option<ErrorCode>,
    pub message: String,
}

/// Live resource reservation vs. per-plugin limit from [`Ledger`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuotaItem {
    pub name: &'static str,
    pub used: u64,
    pub limit: u64,
    pub is_bytes: bool,
}

impl QuotaItem {
    pub fn ratio(&self) -> f32 {
        if self.limit == 0 {
            return 0.0;
        }
        ((self.used as f64) / (self.limit as f64)).clamp(0.0, 1.0) as f32
    }

    pub fn format_usage(&self) -> String {
        if self.is_bytes {
            format!("{} / {}", format_bytes(self.used), format_bytes(self.limit))
        } else {
            format!("{} / {}", self.used, self.limit)
        }
    }
}

/// Immutable point-in-time diagnostic view for one plugin.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginDiagnosticsSnapshot {
    pub plugin_id: String,
    pub installation_id: Option<String>,
    pub last_error: Option<PluginLogEntry>,
    pub dropped_logs: u64,
    pub entries: Vec<PluginLogEntry>,
    pub quotas: Vec<QuotaItem>,
}

impl PluginDiagnosticsSnapshot {
    /// Formats a redacted plain-text report suitable for clipboard export or issue filing.
    pub fn format_report(&self, status_label: &str) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Iris Plugin Diagnostics");
        let _ = writeln!(out, "plugin_id: {}", self.plugin_id);
        let _ = writeln!(
            out,
            "installation_id: {}",
            self.installation_id.as_deref().unwrap_or("none")
        );
        let _ = writeln!(out, "status: {status_label}");
        if let Some(err) = &self.last_error {
            let code_prefix = err
                .code
                .map_or_else(String::new, |c| format!("[{}] ", error_code_display(c)));
            let _ = writeln!(
                out,
                "last_error: {code_prefix}({}) {}",
                err.source.label(),
                err.message
            );
        }
        if self.dropped_logs > 0 {
            let _ = writeln!(out, "dropped_logs: {}", self.dropped_logs);
        }
        if !self.quotas.is_empty() {
            let _ = writeln!(out, "\n[Quotas]");
            for q in &self.quotas {
                let _ = writeln!(
                    out,
                    "- {}: {}",
                    quota_report_label(q.name),
                    q.format_usage()
                );
            }
        }
        let _ = writeln!(
            out,
            "\n[Recent Logs ({}/{MAX_DIAGNOSTIC_LOGS_PER_PLUGIN})]",
            self.entries.len()
        );
        for entry in &self.entries {
            let lvl = log_level_tag(entry.level);
            let code_suffix = entry
                .code
                .map_or_else(String::new, |c| format!(" [{}]", error_code_display(c)));
            let _ = writeln!(
                out,
                "#{} [{}] [{}]{} {}",
                entry.seq,
                lvl,
                entry.source.label(),
                code_suffix,
                entry.message
            );
        }
        out
    }
}

#[derive(Default)]
struct PluginBuffer {
    entries: VecDeque<PluginLogEntry>,
    last_error: Option<PluginLogEntry>,
    dropped_logs: u64,
    last_touched_seq: u64,
}

#[derive(Default)]
struct DiagnosticsState {
    next_seq: u64,
    plugins: BTreeMap<String, PluginBuffer>,
}

impl DiagnosticsState {
    fn alloc_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.saturating_add(1);
        self.next_seq
    }

    fn buffer_mut(&mut self, plugin_id: &str, seq: u64) -> &mut PluginBuffer {
        if !self.plugins.contains_key(plugin_id)
            && self.plugins.len() >= MAX_DIAGNOSTIC_PLUGINS
            && let Some(oldest_key) = self
                .plugins
                .iter()
                .min_by_key(|(_, b)| b.last_touched_seq)
                .map(|(k, _)| k.clone())
        {
            self.plugins.remove(&oldest_key);
        }
        let buf = self.plugins.entry(plugin_id.to_owned()).or_default();
        buf.last_touched_seq = seq;
        buf
    }
}

/// Shared, thread-safe, bounded per-plugin diagnostic ring store owned by `Resources`.
#[derive(Clone, Default)]
pub(crate) struct DiagnosticsStore(Arc<Mutex<DiagnosticsState>>);

impl DiagnosticsStore {
    pub(crate) fn record_log(&self, plugin_id: &str, level: LogLevel, raw_message: &str) {
        self.record(
            plugin_id,
            level,
            DiagnosticSource::GuestLog,
            None,
            raw_message,
            false,
        );
    }

    pub(crate) fn record_dropped_log(&self, plugin_id: &str) {
        if plugin_id.is_empty() {
            return;
        }
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let seq = state.alloc_seq();
        let buf = state.buffer_mut(plugin_id, seq);
        buf.dropped_logs = buf.dropped_logs.saturating_add(1);
    }

    pub(crate) fn record_error(
        &self,
        plugin_id: &str,
        source: DiagnosticSource,
        code: ErrorCode,
        detail: &str,
    ) {
        let source = if code == ErrorCode::QuotaExceeded {
            DiagnosticSource::QuotaDenied
        } else {
            source
        };
        self.record(plugin_id, LogLevel::Error, source, Some(code), detail, true);
    }

    /// Records a fallback host-level error without clobbering a more detailed
    /// actor/validation `last_error` that already captured the same `ErrorCode`.
    pub(crate) fn record_fallback_error(
        &self,
        plugin_id: &str,
        source: DiagnosticSource,
        code: ErrorCode,
        detail: &str,
    ) {
        if plugin_id.is_empty() {
            return;
        }
        let already_recorded = {
            let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            state
                .plugins
                .get(plugin_id)
                .and_then(|b| b.last_error.as_ref())
                .is_some_and(|e| e.code == Some(code))
        };
        if !already_recorded {
            self.record_error(plugin_id, source, code, detail);
        }
    }

    pub(crate) fn record_lifecycle(&self, plugin_id: &str, message: &str) {
        self.record(
            plugin_id,
            LogLevel::Info,
            DiagnosticSource::Lifecycle,
            None,
            message,
            false,
        );
    }

    pub(crate) fn record_warning(&self, plugin_id: &str, message: &str) {
        self.record(
            plugin_id,
            LogLevel::Warn,
            DiagnosticSource::Lifecycle,
            None,
            message,
            false,
        );
    }

    pub(crate) fn clear(&self, plugin_id: &str) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(buf) = state.plugins.get_mut(plugin_id) {
            buf.entries.clear();
            buf.last_error = None;
            buf.dropped_logs = 0;
        }
    }

    pub(crate) fn remove(&self, plugin_id: &str) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.plugins.remove(plugin_id);
    }

    pub(crate) fn snapshot(
        &self,
        plugin_id: &str,
        installation_id: Option<&str>,
        ledger: &Ledger,
    ) -> PluginDiagnosticsSnapshot {
        let (last_error, dropped_logs, entries) = {
            let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            match state.plugins.get(plugin_id) {
                Some(buf) => (
                    buf.last_error.clone(),
                    buf.dropped_logs,
                    buf.entries.iter().cloned().collect(),
                ),
                None => (None, 0, Vec::new()),
            }
        };
        let quotas = installation_id
            .map(|owner| {
                ledger
                    .owner_quotas(owner)
                    .into_iter()
                    .map(|(kind, used, limit)| {
                        let (name, is_bytes) = kind.display_meta();
                        QuotaItem {
                            name,
                            used,
                            limit,
                            is_bytes,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        PluginDiagnosticsSnapshot {
            plugin_id: plugin_id.to_owned(),
            installation_id: installation_id.map(str::to_owned),
            last_error,
            dropped_logs,
            entries,
            quotas,
        }
    }

    fn record(
        &self,
        plugin_id: &str,
        level: LogLevel,
        source: DiagnosticSource,
        code: Option<ErrorCode>,
        raw_message: &str,
        update_last_error: bool,
    ) {
        if plugin_id.is_empty() {
            return;
        }
        // Single redaction path: every diagnostic message is redacted, stripped of
        // control/bidi characters, and clamped to <= 512 UTF-8 bytes before storage.
        let message = sanitize_diagnostic_message(raw_message);
        let timestamp_ms = now_unix_ms();
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let seq = state.alloc_seq();
        let entry = PluginLogEntry {
            seq,
            timestamp_ms,
            level,
            source,
            code,
            message,
        };
        let buf = state.buffer_mut(plugin_id, seq);
        if update_last_error {
            buf.last_error = Some(entry.clone());
        }
        if buf.entries.len() >= MAX_DIAGNOSTIC_LOGS_PER_PLUGIN {
            buf.entries.pop_front();
        }
        buf.entries.push_back(entry);
    }
}

fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Redacts secrets via `iris_core::logging::redact_text`, collapses line breaks,
/// strips control/bidi characters, and clamps to `<= MAX_DIAGNOSTIC_MESSAGE_BYTES`.
pub(crate) fn sanitize_diagnostic_message(raw: &str) -> String {
    let redacted = logging::redact_text(raw);
    let mut cleaned = String::with_capacity(redacted.len().min(MAX_DIAGNOSTIC_MESSAGE_BYTES));
    let mut truncated = false;
    for ch in redacted.chars() {
        let mapped = match ch {
            '\r' | '\n' | '\t' => ' ',
            c if c.is_control() || is_bidi_control(c) => continue,
            c => c,
        };
        if cleaned.len() + mapped.len_utf8() > MAX_DIAGNOSTIC_MESSAGE_BYTES {
            truncated = true;
            break;
        }
        cleaned.push(mapped);
    }
    if truncated {
        const ELLIPSIS: &str = "…";
        while cleaned.len() + ELLIPSIS.len() > MAX_DIAGNOSTIC_MESSAGE_BYTES {
            if cleaned.pop().is_none() {
                break;
            }
        }
        cleaned.push_str(ELLIPSIS);
    }
    cleaned
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn log_level_tag(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Debug => "DEBUG",
        LogLevel::Info => "INFO",
        LogLevel::Warn => "WARN",
        LogLevel::Error => "ERROR",
    }
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        actor::{Actor, Executor, Operation, Spawn, Status, TaskContext},
        engine::RuntimeEngine,
        instance::Blob,
        ledger::Resource,
        pool::IoPool,
    };
    use iris_api::v2::{Generation, Role, task::Task};
    use iris_base::rt::CancelToken;
    use std::{
        collections::BTreeSet,
        time::{Duration, Instant},
    };

    #[test]
    fn redacts_secrets_strips_controls_and_clamps_utf8_to_512_bytes() {
        logging::register_sensitive_keys(&["bili_sess_test".to_owned()]);
        let store = DiagnosticsStore::default();
        let ledger = Ledger::default();
        let raw = "Authorization: Bearer super_secret_tok\nhttps://api.example.com/v1?token=abc123 bili_sess_test=xyz999 tail\u{202E}\x07";
        store.record_log("demo.plugin", LogLevel::Warn, raw);

        let snap = store.snapshot("demo.plugin", None, &ledger);
        assert_eq!(snap.entries.len(), 1);
        let msg = &snap.entries[0].message;
        assert!(!msg.contains("super_secret_tok"), "bearer leaked: {msg}");
        assert!(!msg.contains("abc123"), "query token leaked: {msg}");
        assert!(!msg.contains("xyz999"), "sensitive_key leaked: {msg}");
        assert!(msg.contains("tail"), "benign text dropped: {msg}");
        assert!(!msg.contains('\n') && !msg.contains('\u{202E}') && !msg.contains('\x07'));

        // Multi-byte UTF-8 clamping never splits a char and stays <= 512 bytes.
        let long_cn = "中".repeat(300);
        store.record_log("demo.plugin", LogLevel::Info, &long_cn);
        let snap2 = store.snapshot("demo.plugin", None, &ledger);
        let clamped = &snap2.entries[1].message;
        assert!(clamped.len() <= MAX_DIAGNOSTIC_MESSAGE_BYTES);
        assert!(clamped.ends_with('…'));
    }

    #[test]
    fn ring_buffer_evicts_oldest_at_64_tracks_dropped_and_caps_plugins() {
        let store = DiagnosticsStore::default();
        let ledger = Ledger::default();
        for i in 0..80u32 {
            store.record_log("p.ring", LogLevel::Debug, &format!("msg-{i}"));
        }
        store.record_dropped_log("p.ring");
        store.record_dropped_log("p.ring");

        let snap = store.snapshot("p.ring", None, &ledger);
        assert_eq!(snap.entries.len(), MAX_DIAGNOSTIC_LOGS_PER_PLUGIN);
        assert_eq!(snap.entries.first().unwrap().message, "msg-16");
        assert_eq!(snap.entries.last().unwrap().message, "msg-79");
        assert_eq!(snap.dropped_logs, 2);

        store.clear("p.ring");
        let cleared = store.snapshot("p.ring", None, &ledger);
        assert!(cleared.entries.is_empty());
        assert_eq!(cleared.dropped_logs, 0);
        assert!(cleared.last_error.is_none());

        // Cap total tracked plugins to MAX_DIAGNOSTIC_PLUGINS.
        for i in 0..(MAX_DIAGNOSTIC_PLUGINS + 6) {
            store.record_log(&format!("p.{i:03}"), LogLevel::Info, "hi");
        }
        let state = store.0.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(state.plugins.len() <= MAX_DIAGNOSTIC_PLUGINS);
    }

    #[test]
    fn snapshot_includes_live_ledger_quotas_and_formats_report() {
        let store = DiagnosticsStore::default();
        let ledger = Ledger::default();
        let _hold = ledger
            .reserve(
                "inst-42",
                &[(Resource::HostBytes, 8 << 20), (Resource::Http, 3)],
            )
            .unwrap();
        store.record_error(
            "demo.net",
            DiagnosticSource::HostError,
            ErrorCode::QuotaExceeded,
            "exceeded quota",
        );

        let snap = store.snapshot("demo.net", Some("inst-42"), &ledger);
        assert_eq!(
            snap.last_error.as_ref().map(|e| e.source),
            Some(DiagnosticSource::QuotaDenied)
        );
        assert!(
            snap.quotas
                .iter()
                .any(|q| q.name == "宿主内存" && q.used == 8 << 20 && q.is_bytes)
        );
        assert!(
            snap.quotas
                .iter()
                .any(|q| q.name == "HTTP 连接" && q.used == 3 && !q.is_bytes)
        );
        let report = snap.format_report("Failed (Quota exceeded)");
        assert!(report.contains("plugin_id: demo.net"));
        assert!(report.contains("installation_id: inst-42"));
        assert!(report.contains("[Quota exceeded]"));
        assert!(report.contains("(Quota Denied)"));
        assert!(report.contains("Host Memory: 8.0 MiB"));
        assert!(report.contains("HTTP Connections: 3 /"));
        assert!(!report.contains("QuotaExceeded"));
        assert!(!report.contains("宿主内存"));
    }

    struct NoopExecutor;
    impl Executor for NoopExecutor {
        fn prepare(
            &self,
            _task: Task,
            _blobs: &BTreeMap<u64, Arc<Blob>>,
            _context: TaskContext,
        ) -> Result<Operation, ErrorCode> {
            Err(ErrorCode::Unsupported)
        }
        fn close(&self, _handle: u64) -> Result<(), ErrorCode> {
            Err(ErrorCode::StaleHandle)
        }
        fn stop(&self) {}
    }

    #[test]
    fn actor_captures_guest_error_message_and_redacts_it_into_diagnostics() {
        let reply = r#"{"error":{"code":-1,"message":"bad field token=leak_me_999"}}"#;
        let len = reply.len();
        let wat = format!(
            r#"(module
                (memory (export "memory") 1)
                (data (i32.const 1024) "{escaped}")
                (func (export "iris_abi_version") (result i32) i32.const 2)
                (func (export "iris_alloc") (param i32) (result i32) i32.const 2048)
                (func (export "iris_dealloc") (param i32 i32))
                (func (export "iris_on_event") (param i32 i32) (result i64)
                    (i64.or (i64.shl (i64.const 1024) (i64.const 32)) (i64.const {len}))
                )
            )"#,
            escaped = reply.replace('"', "\\\"")
        );
        let wasm = wat::parse_str(&wat).unwrap();
        let engine = RuntimeEngine::new().unwrap();
        let module = engine.compile(&wasm, &CancelToken::new()).unwrap();
        let ledger = Ledger::default();
        let io = IoPool::new().unwrap();
        let diagnostics = DiagnosticsStore::default();

        let actor = Actor::spawn_with_diagnostics(
            Spawn {
                engine,
                module,
                role: Role::Control,
                owner: "inst-guest-err".into(),
                grants: BTreeSet::new(),
                ledger: ledger.clone(),
                io,
                executor: Arc::new(NoopExecutor),
                generation: Generation::default(),
                wake: Arc::new(|| {}),
            },
            "demo.err".into(),
            diagnostics.clone(),
        )
        .unwrap();

        actor
            .send(br#"{"event":"window_closed","window":"1"}"#.to_vec())
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if matches!(actor.status(), Status::Failed(ErrorCode::InvalidArgument)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(actor.status(), Status::Failed(ErrorCode::InvalidArgument));

        let snap = diagnostics.snapshot("demo.err", Some("inst-guest-err"), &ledger);
        let last = snap.last_error.expect("expected captured GuestError");
        assert_eq!(last.code, Some(ErrorCode::InvalidArgument));
        assert!(last.message.contains("bad field"));
        assert!(
            !last.message.contains("leak_me_999"),
            "secret leaked: {}",
            last.message
        );
    }
}
