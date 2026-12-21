//! Safe Mode launch resolution and startup crash-loop guard (`startup-health.json`).
//!
//! Persists only minimal, non-sensitive startup health counters (`version`,
//! `consecutive_incomplete_starts`, `in_progress`, PID, and epoch-millisecond
//! timestamps) using atomic writes and Fail-Closed protection for corrupt files.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use iris_base::{bounded_json, fs_util};
use serde::{Deserialize, Serialize};

use crate::write_guard::WriteGuard;

/// Number of consecutive incomplete normal launches required before prompting
/// the user to enter Safe Mode on the next normal launch.
pub const STARTUP_CRASH_LOOP_THRESHOLD: u32 = 2;

/// Current schema version for `startup-health.json`.
pub const STARTUP_HEALTH_VERSION: u32 = 1;

/// Filename persisted inside the Iris configuration/data directory.
pub const STARTUP_HEALTH_FILE_NAME: &str = "startup-health.json";

/// Bounded read/write ceiling for `startup-health.json` (16 KiB).
const MAX_STARTUP_HEALTH_BYTES: usize = 16 * 1024;

/// Reason the current process entered Safe Mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafeModeReason {
    /// Explicit `--safe-mode` command-line flag.
    CliFlag,
    /// Modifier key (Shift) held during launch.
    ShiftKey,
    /// User chose Safe Mode from the startup crash-loop recovery prompt.
    CrashLoopPrompt,
}

/// Effective launch mode for the current application process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LaunchMode {
    #[default]
    Normal,
    SafeMode(SafeModeReason),
}

impl LaunchMode {
    /// Returns `true` when running in Safe Mode.
    pub const fn is_safe_mode(self) -> bool {
        matches!(self, Self::SafeMode(_))
    }

    /// Returns the Safe Mode entry reason, or `None` for normal launches.
    pub const fn safe_mode_reason(self) -> Option<SafeModeReason> {
        match self {
            Self::Normal => None,
            Self::SafeMode(reason) => Some(reason),
        }
    }
}

/// Decision produced by [`StartupHealthStore::begin_normal_launch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupDecision {
    /// Proceed with normal startup (this attempt is now marked `in_progress`).
    ProceedNormal,
    /// Consecutive incomplete startup threshold reached; prompt user before
    /// proceeding with normal startup or entering Safe Mode.
    PromptSafeMode { consecutive_failures: u32 },
}

/// Resolves explicit manual Safe Mode triggers before checking crash-loop health.
///
/// `--safe-mode` (`CliFlag`) takes precedence over holding Shift (`ShiftKey`).
pub fn resolve_launch_mode(cli_safe_mode: bool, shift_held: bool) -> Option<SafeModeReason> {
    if cli_safe_mode {
        Some(SafeModeReason::CliFlag)
    } else if shift_held {
        Some(SafeModeReason::ShiftKey)
    } else {
        None
    }
}

/// Returns the default path to `startup-health.json` inside the Iris data directory.
pub fn startup_health_path() -> Option<PathBuf> {
    fs_util::data_dir().map(|dir| dir.join(STARTUP_HEALTH_FILE_NAME))
}

/// Returns the current wall-clock time in Unix epoch milliseconds.
pub fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| u64::try_from(dur.as_millis()).unwrap_or(u64::MAX))
}

/// Strictly bounded, zero-PII record persisted at `<config_dir>/startup-health.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartupHealthRecord {
    pub version: u32,
    pub consecutive_incomplete_starts: u32,
    pub in_progress: bool,
    pub in_progress_pid: Option<u32>,
    pub in_progress_started_ms: Option<u64>,
    pub last_success_ms: Option<u64>,
}

impl Default for StartupHealthRecord {
    fn default() -> Self {
        Self {
            version: STARTUP_HEALTH_VERSION,
            consecutive_incomplete_starts: 0,
            in_progress: false,
            in_progress_pid: None,
            in_progress_started_ms: None,
            last_success_ms: None,
        }
    }
}

#[derive(Debug)]
enum LoadFailure {
    Io(io::ErrorKind),
    BoundedJson(bounded_json::BoundedJsonError),
    UnsupportedVersion(u32),
}

impl std::fmt::Display for LoadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(kind) => write!(f, "I/O error ({kind:?})"),
            Self::BoundedJson(err) => write!(f, "{err}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported schema version {v}"),
        }
    }
}

fn read_bounded_bytes(path: &Path) -> io::Result<Vec<u8>> {
    fs_util::retry_sharing_violation(|| {
        let Some(file) = fs_util::open_regular_file(path)? else {
            return Err(io::ErrorKind::NotFound.into());
        };
        let mut buf = Vec::new();
        file.take((MAX_STARTUP_HEALTH_BYTES + 1) as u64)
            .read_to_end(&mut buf)?;
        Ok(buf)
    })
}

fn load_record(path: &Path) -> Result<Option<StartupHealthRecord>, LoadFailure> {
    let bytes = match read_bounded_bytes(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(LoadFailure::Io(err.kind())),
    };
    let record: StartupHealthRecord =
        bounded_json::decode(&bytes, MAX_STARTUP_HEALTH_BYTES).map_err(LoadFailure::BoundedJson)?;
    if record.version != STARTUP_HEALTH_VERSION {
        return Err(LoadFailure::UnsupportedVersion(record.version));
    }
    Ok(Some(record))
}

/// Manages `<config_dir>/startup-health.json` with atomic writes and Fail-Closed
/// corruption protection.
#[derive(Clone, Debug)]
pub struct StartupHealthStore {
    path: Option<PathBuf>,
    record: StartupHealthRecord,
    write_guard: WriteGuard,
    claimed_in_progress: bool,
}

impl StartupHealthStore {
    /// Opens the store at the default `<config_dir>/startup-health.json` path.
    ///
    /// If the platform data directory cannot be resolved, degrades gracefully to
    /// an in-memory store so manual Safe Mode and normal launches still work.
    pub fn open_default() -> Self {
        match startup_health_path() {
            Some(path) => Self::new(path),
            None => Self {
                path: None,
                record: StartupHealthRecord::default(),
                write_guard: WriteGuard::default(),
                claimed_in_progress: false,
            },
        }
    }

    /// Opens the store at `<config_dir>/startup-health.json`.
    pub fn in_config_dir(config_dir: &Path) -> Self {
        Self::new(config_dir.join(STARTUP_HEALTH_FILE_NAME))
    }

    /// Opens the store at an explicit file path, loading any existing record
    /// Fail-Closed (corrupt or unreadable files block subsequent overwrites).
    pub fn new(path: PathBuf) -> Self {
        let mut store = Self {
            path: Some(path),
            record: StartupHealthRecord::default(),
            write_guard: WriteGuard::default(),
            claimed_in_progress: false,
        };
        store.reload_from_disk();
        store
    }

    /// Backing file path, if any.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Returns `true` when disk loading failed and writes are blocked to preserve
    /// the original file on disk.
    pub fn is_write_blocked(&self) -> bool {
        self.write_guard.is_blocked()
    }

    /// Current in-memory startup health record.
    pub fn record(&self) -> &StartupHealthRecord {
        &self.record
    }

    fn reload_from_disk(&mut self) {
        let Some(path) = self.path.as_deref() else {
            return;
        };
        match load_record(path) {
            Ok(Some(record)) => {
                self.record = record;
                self.write_guard.clear();
            }
            Ok(None) => {
                self.record = StartupHealthRecord::default();
                self.write_guard.clear();
            }
            Err(err) => {
                log::warn!(
                    "reading startup-health.json failed ({err}); preserving file on disk and blocking writes"
                );
                self.record = StartupHealthRecord::default();
                self.write_guard.mark_load_error();
            }
        }
    }

    fn persist_best_effort(&self) {
        if self.write_guard.is_blocked() {
            return;
        }
        let Some(path) = self.path.as_deref() else {
            return;
        };
        let Ok(bytes) = bounded_json::encode(&self.record, MAX_STARTUP_HEALTH_BYTES) else {
            log::warn!("encoding startup-health.json failed; continuing without persisting");
            return;
        };
        if let Err(err) = fs_util::atomic_write(path, &bytes) {
            log::warn!(
                "writing startup-health.json failed ({:?}); continuing in degraded mode",
                err.kind()
            );
        }
    }

    /// Evaluates startup health for a normal (non-Safe-Mode) launch.
    ///
    /// - If the previous attempt was still `in_progress` (crashed before
    ///   [`Self::mark_startup_succeeded`]), increments `consecutive_incomplete_starts`.
    /// - If `consecutive_incomplete_starts >= STARTUP_CRASH_LOOP_THRESHOLD`,
    ///   writes the updated counter with `in_progress = false` and returns
    ///   [`StartupDecision::PromptSafeMode`] without claiming an active attempt.
    /// - Otherwise marks `in_progress = true` with `pid`/`now_ms`, writes
    ///   atomically, and returns [`StartupDecision::ProceedNormal`].
    pub fn begin_normal_launch(&mut self, pid: u32, now_ms: u64) -> StartupDecision {
        self.reload_from_disk();
        if self.record.in_progress {
            self.record.consecutive_incomplete_starts =
                self.record.consecutive_incomplete_starts.saturating_add(1);
        }
        if self.record.consecutive_incomplete_starts >= STARTUP_CRASH_LOOP_THRESHOLD {
            self.record.in_progress = false;
            self.record.in_progress_pid = None;
            self.record.in_progress_started_ms = None;
            self.claimed_in_progress = false;
            self.persist_best_effort();
            return StartupDecision::PromptSafeMode {
                consecutive_failures: self.record.consecutive_incomplete_starts,
            };
        }
        self.record.in_progress = true;
        self.record.in_progress_pid = Some(pid);
        self.record.in_progress_started_ms = Some(now_ms);
        self.claimed_in_progress = true;
        self.persist_best_effort();
        StartupDecision::ProceedNormal
    }

    /// Grants this single normal-launch retry after the user chose to continue
    /// normally from a crash-loop prompt.
    ///
    /// Marks `in_progress = true` without resetting `consecutive_incomplete_starts`
    /// so that if this retry also crashes before reaching
    /// [`Self::mark_startup_succeeded`], the next launch still prompts.
    pub fn begin_normal_retry_after_prompt(&mut self, pid: u32, now_ms: u64) {
        self.record.in_progress = true;
        self.record.in_progress_pid = Some(pid);
        self.record.in_progress_started_ms = Some(now_ms);
        self.claimed_in_progress = true;
        self.persist_best_effort();
    }

    /// Records that normal startup completed successfully (e.g., first window
    /// opened cleanly), clearing the failure counter and `in_progress` flag.
    ///
    /// Subsequent crashes during normal runtime will therefore NOT increment
    /// `consecutive_incomplete_starts` or trigger the startup-loop prompt.
    pub fn mark_startup_succeeded(&mut self, now_ms: u64) {
        self.record.consecutive_incomplete_starts = 0;
        self.record.in_progress = false;
        self.record.in_progress_pid = None;
        self.record.in_progress_started_ms = None;
        self.record.last_success_ms = Some(now_ms);
        self.claimed_in_progress = false;
        self.persist_best_effort();
    }

    /// Records that the process entered Safe Mode.
    ///
    /// Does NOT mark normal startup succeeded (preserving any accumulated
    /// `consecutive_incomplete_starts`) and does NOT increment the normal failure
    /// counter.
    pub fn record_safe_mode_entered(&mut self) {
        if self.claimed_in_progress {
            self.record.in_progress = false;
            self.record.in_progress_pid = None;
            self.record.in_progress_started_ms = None;
            self.claimed_in_progress = false;
            self.persist_best_effort();
        }
    }

    /// Clears `in_progress = false` without incrementing `consecutive_incomplete_starts`,
    /// strictly when *this* store instance claimed `in_progress` (via
    /// [`Self::begin_normal_launch`] or [`Self::begin_normal_retry_after_prompt`]).
    ///
    /// Never clears an unclaimed on-disk `in_progress` left by a prior crash or
    /// another live instance. Callers should handle `--help`/`--version` and
    /// single-instance argument forwarding strictly before calling
    /// [`Self::begin_normal_launch`].
    pub fn cancel_pending_launch(&mut self) {
        if self.claimed_in_progress {
            self.record.in_progress = false;
            self.record.in_progress_pid = None;
            self.record.in_progress_started_ms = None;
            self.claimed_in_progress = false;
            self.persist_best_effort();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use crate::test_util::TestDir;

    use super::{
        LaunchMode, STARTUP_CRASH_LOOP_THRESHOLD, STARTUP_HEALTH_FILE_NAME, STARTUP_HEALTH_VERSION,
        SafeModeReason, StartupDecision, StartupHealthRecord, StartupHealthStore,
        resolve_launch_mode,
    };

    #[test]
    fn resolve_launch_mode_prioritizes_cli_flag_over_shift_key() {
        assert_eq!(resolve_launch_mode(false, false), None);
        assert_eq!(
            resolve_launch_mode(false, true),
            Some(SafeModeReason::ShiftKey)
        );
        assert_eq!(
            resolve_launch_mode(true, false),
            Some(SafeModeReason::CliFlag)
        );
        assert_eq!(
            resolve_launch_mode(true, true),
            Some(SafeModeReason::CliFlag)
        );

        assert!(!LaunchMode::Normal.is_safe_mode());
        assert_eq!(LaunchMode::Normal.safe_mode_reason(), None);
        assert!(LaunchMode::SafeMode(SafeModeReason::CrashLoopPrompt).is_safe_mode());
        assert_eq!(
            LaunchMode::SafeMode(SafeModeReason::CrashLoopPrompt).safe_mode_reason(),
            Some(SafeModeReason::CrashLoopPrompt)
        );
    }

    #[test]
    fn crash_loop_prompts_at_threshold_two_and_recovers_after_success() {
        let dir = TestDir::new("safe-mode-threshold");

        // Launch 1 starts normally and crashes before marking success.
        let mut launch1 = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            launch1.begin_normal_launch(1001, 10_000),
            StartupDecision::ProceedNormal
        );
        assert!(launch1.record().in_progress);
        assert_eq!(launch1.record().consecutive_incomplete_starts, 0);

        // Launch 2 detects incomplete Launch 1 (count = 1 < threshold 2), proceeds, and crashes.
        let mut launch2 = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            launch2.begin_normal_launch(1002, 20_000),
            StartupDecision::ProceedNormal
        );
        assert!(launch2.record().in_progress);
        assert_eq!(launch2.record().consecutive_incomplete_starts, 1);

        // Launch 3 detects incomplete Launch 2 (count = 2 >= threshold 2) -> prompts without claiming in_progress.
        let mut launch3 = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            launch3.begin_normal_launch(1003, 30_000),
            StartupDecision::PromptSafeMode {
                consecutive_failures: STARTUP_CRASH_LOOP_THRESHOLD,
            }
        );
        assert!(!launch3.record().in_progress);
        assert_eq!(launch3.record().in_progress_pid, None);
        assert_eq!(launch3.record().in_progress_started_ms, None);
        assert_eq!(launch3.record().consecutive_incomplete_starts, 2);

        // User chooses normal retry: grants this single attempt without clearing failure count yet.
        launch3.begin_normal_retry_after_prompt(1003, 30_500);
        assert!(launch3.record().in_progress);
        assert_eq!(launch3.record().in_progress_pid, Some(1003));
        assert_eq!(launch3.record().consecutive_incomplete_starts, 2);

        // Retry crashes too -> Launch 4 still prompts with incremented failure count (3).
        let mut launch4 = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            launch4.begin_normal_launch(1004, 40_000),
            StartupDecision::PromptSafeMode {
                consecutive_failures: 3,
            }
        );
        assert!(!launch4.record().in_progress);

        // User retries again and this time startup succeeds -> clears counter!
        launch4.begin_normal_retry_after_prompt(1004, 40_500);
        launch4.mark_startup_succeeded(41_000);
        assert!(!launch4.record().in_progress);
        assert_eq!(launch4.record().consecutive_incomplete_starts, 0);
        assert_eq!(launch4.record().last_success_ms, Some(41_000));

        // Next launch proceeds normally.
        let mut launch5 = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            launch5.begin_normal_launch(1005, 50_000),
            StartupDecision::ProceedNormal
        );
        assert_eq!(launch5.record().consecutive_incomplete_starts, 0);
    }

    #[test]
    fn post_success_runtime_crashes_never_trigger_startup_prompt() {
        let dir = TestDir::new("safe-mode-post-success");

        for i in 0..5u32 {
            let mut store = StartupHealthStore::in_config_dir(dir.path());
            assert_eq!(
                store.begin_normal_launch(2000 + i, u64::from(i) * 1000 + 100),
                StartupDecision::ProceedNormal
            );
            store.mark_startup_succeeded(u64::from(i) * 1000 + 250);
            // Simulate hard crash *after* startup succeeded by simply dropping without further calls.
        }

        let persisted = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(persisted.record().consecutive_incomplete_starts, 0);
        assert!(!persisted.record().in_progress);
        assert_eq!(persisted.record().last_success_ms, Some(4250));
    }

    #[test]
    fn safe_mode_entry_neither_clears_nor_increments_normal_failure_count() {
        let dir = TestDir::new("safe-mode-no-clear");

        // Trigger crash-loop prompt (2 incomplete normal launches).
        let mut l1 = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            l1.begin_normal_launch(1, 100),
            StartupDecision::ProceedNormal
        );
        let mut l2 = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            l2.begin_normal_launch(2, 200),
            StartupDecision::ProceedNormal
        );
        let mut l3 = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            l3.begin_normal_launch(3, 300),
            StartupDecision::PromptSafeMode {
                consecutive_failures: 2
            }
        );

        // User enters Safe Mode from the prompt.
        l3.record_safe_mode_entered();
        assert_eq!(l3.record().consecutive_incomplete_starts, 2);
        assert!(!l3.record().in_progress);

        // Another manual Safe Mode session also leaves count at 2 (neither 0 nor 3).
        let mut l4_manual_safe = StartupHealthStore::in_config_dir(dir.path());
        l4_manual_safe.record_safe_mode_entered();
        assert_eq!(l4_manual_safe.record().consecutive_incomplete_starts, 2);
        assert!(!l4_manual_safe.record().in_progress);

        // Next normal launch still sees count == 2 (not incremented to 3, not cleared to 0).
        let mut l5 = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            l5.begin_normal_launch(5, 500),
            StartupDecision::PromptSafeMode {
                consecutive_failures: 2
            }
        );

        // Also verify manual Safe Mode after a single incomplete normal launch
        // neither erases the pending incomplete start nor double-counts it.
        let dir2 = TestDir::new("safe-mode-manual-between-crashes");
        let mut c1 = StartupHealthStore::in_config_dir(dir2.path());
        assert_eq!(
            c1.begin_normal_launch(10, 100),
            StartupDecision::ProceedNormal
        );
        let mut manual_safe = StartupHealthStore::in_config_dir(dir2.path());
        manual_safe.record_safe_mode_entered();
        assert!(manual_safe.record().in_progress);
        assert_eq!(manual_safe.record().consecutive_incomplete_starts, 0);
        let mut c2 = StartupHealthStore::in_config_dir(dir2.path());
        assert_eq!(
            c2.begin_normal_launch(11, 200),
            StartupDecision::ProceedNormal
        );
        assert_eq!(c2.record().consecutive_incomplete_starts, 1);
    }

    #[test]
    fn cancel_pending_launch_clears_in_progress_without_counting_failure() {
        let dir = TestDir::new("safe-mode-cancel");

        let mut launch1 = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            launch1.begin_normal_launch(3001, 1000),
            StartupDecision::ProceedNormal
        );
        // Clean early exit before first window (e.g. forwarded args to existing instance).
        launch1.cancel_pending_launch();
        assert!(!launch1.record().in_progress);
        assert_eq!(launch1.record().consecutive_incomplete_starts, 0);

        let mut launch2 = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            launch2.begin_normal_launch(3002, 2000),
            StartupDecision::ProceedNormal
        );
        assert_eq!(launch2.record().consecutive_incomplete_starts, 0);

        // Cancelling a recovery dialog also leaves counter unchanged and in_progress=false.
        let mut launch3 = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            launch3.begin_normal_launch(3003, 3000),
            StartupDecision::ProceedNormal
        );
        let mut launch4 = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            launch4.begin_normal_launch(3004, 4000),
            StartupDecision::PromptSafeMode {
                consecutive_failures: 2
            }
        );
        launch4.cancel_pending_launch();
        assert!(!launch4.record().in_progress);
        assert_eq!(launch4.record().consecutive_incomplete_starts, 2);

        // Cancelling after starting a retry clears in_progress without incrementing past 2.
        launch4.begin_normal_retry_after_prompt(3004, 4100);
        assert!(launch4.record().in_progress);
        launch4.cancel_pending_launch();
        assert!(!launch4.record().in_progress);
        assert_eq!(launch4.record().consecutive_incomplete_starts, 2);
    }

    #[test]
    fn cancel_pending_launch_never_erases_unclaimed_prior_crash() {
        let dir = TestDir::new("safe-mode-cancel-unclaimed");

        // Primary launch 1 starts and crashes (or is still running) with in_progress = true.
        let mut primary = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            primary.begin_normal_launch(7001, 10_000),
            StartupDecision::ProceedNormal
        );
        assert!(primary.record().in_progress);

        // Secondary / early-exit process opens the store WITHOUT calling begin_normal_launch
        // and calls cancel_pending_launch(): MUST NOT clear the unclaimed on-disk in_progress!
        let mut secondary = StartupHealthStore::in_config_dir(dir.path());
        assert!(secondary.record().in_progress);
        secondary.cancel_pending_launch();
        assert!(secondary.record().in_progress);
        assert_eq!(secondary.record().in_progress_pid, Some(7001));

        // Fresh reload verifies disk still records the unclaimed crash and counts it.
        let mut next = StartupHealthStore::in_config_dir(dir.path());
        assert!(next.record().in_progress);
        assert_eq!(
            next.begin_normal_launch(7002, 20_000),
            StartupDecision::ProceedNormal
        );
        assert_eq!(next.record().consecutive_incomplete_starts, 1);
    }

    #[test]
    fn persisted_json_contains_strict_zero_pii_schema_only() {
        let dir = TestDir::new("safe-mode-zero-pii");
        let mut store = StartupHealthStore::in_config_dir(dir.path());
        assert_eq!(
            store.begin_normal_launch(4242, 1_700_000_000_000),
            StartupDecision::ProceedNormal
        );

        let path = dir.path().join(STARTUP_HEALTH_FILE_NAME);
        let raw = std::fs::read_to_string(&path).expect("startup-health.json written");
        let value: serde_json::Value = serde_json::from_str(&raw).expect("valid JSON");
        let obj = value.as_object().expect("JSON object");
        let keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
        let expected: BTreeSet<&str> = [
            "version",
            "consecutive_incomplete_starts",
            "in_progress",
            "in_progress_pid",
            "in_progress_started_ms",
            "last_success_ms",
        ]
        .into_iter()
        .collect();
        assert_eq!(keys, expected);
        assert_eq!(obj["version"], STARTUP_HEALTH_VERSION);
        assert_eq!(obj["in_progress"], true);
        assert_eq!(obj["in_progress_pid"], 4242);

        // Verify strict deny_unknown_fields on the schema.
        let extra = r#"{"version":1,"consecutive_incomplete_starts":0,"in_progress":false,"in_progress_pid":null,"in_progress_started_ms":null,"last_success_ms":null,"media_path":"/secret.mp4"}"#;
        assert!(serde_json::from_str::<StartupHealthRecord>(extra).is_err());
    }

    #[test]
    fn corrupt_or_unknown_field_file_is_fail_closed_and_preserved_on_disk() {
        let oversized = format!(
            "{{\"version\":1,\"consecutive_incomplete_starts\":0,\"in_progress\":false,\"in_progress_pid\":null,\"in_progress_started_ms\":null,\"last_success_ms\":null{}}}",
            " ".repeat(20 * 1024)
        );
        for (label, payload) in [
            ("corrupt-syntax", "{not valid json"),
            (
                "unknown-field",
                r#"{"version":1,"consecutive_incomplete_starts":0,"in_progress":false,"in_progress_pid":null,"in_progress_started_ms":null,"last_success_ms":null,"extra":1}"#,
            ),
            (
                "duplicate-key",
                r#"{"version":1,"version":1,"consecutive_incomplete_starts":0,"in_progress":false,"in_progress_pid":null,"in_progress_started_ms":null,"last_success_ms":null}"#,
            ),
            (
                "future-version",
                r#"{"version":99,"consecutive_incomplete_starts":0,"in_progress":false,"in_progress_pid":null,"in_progress_started_ms":null,"last_success_ms":null}"#,
            ),
            ("oversized", oversized.as_str()),
        ] {
            let dir = TestDir::new(&format!("safe-mode-fail-closed-{label}"));
            let path = dir.path().join(STARTUP_HEALTH_FILE_NAME);
            std::fs::write(&path, payload).expect("seed corrupt file");

            let mut store = StartupHealthStore::in_config_dir(dir.path());
            assert!(store.is_write_blocked(), "{label} must block writes");
            assert_eq!(
                store.begin_normal_launch(5001, 10_000),
                StartupDecision::ProceedNormal
            );
            store.mark_startup_succeeded(11_000);
            store.record_safe_mode_entered();
            store.cancel_pending_launch();

            // Original file bytes on disk MUST remain completely untouched!
            let on_disk = std::fs::read_to_string(&path).expect("corrupt file preserved");
            assert_eq!(on_disk, payload, "{label} must preserve original file");
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_startup_health_file_is_fail_closed_without_following_target() {
        let dir = TestDir::new("safe-mode-symlink");
        let target = dir.path().join("target.json");
        let path = dir.path().join(STARTUP_HEALTH_FILE_NAME);
        std::fs::write(&target, b"{}").expect("seed target");
        std::os::unix::fs::symlink(&target, &path).expect("create symlink");

        let mut store = StartupHealthStore::in_config_dir(dir.path());
        assert!(store.is_write_blocked());
        store.begin_normal_launch(5001, 10_000);
        store.mark_startup_succeeded(11_000);
        assert_eq!(std::fs::read(&target).unwrap(), b"{}");
    }

    #[test]
    fn unwritable_backing_path_degrades_gracefully_without_panicking() {
        let dir = TestDir::new("safe-mode-unwritable");
        // Put a directory at the target file path so both read and atomic rename fail.
        let path = dir.path().join(STARTUP_HEALTH_FILE_NAME);
        std::fs::create_dir(&path).expect("create blocking directory");

        let mut store = StartupHealthStore::in_config_dir(dir.path());
        assert!(store.is_write_blocked());
        assert_eq!(
            store.begin_normal_launch(6001, 10_000),
            StartupDecision::ProceedNormal
        );
        store.begin_normal_retry_after_prompt(6001, 10_100);
        store.record_safe_mode_entered();
        store.mark_startup_succeeded(10_200);
        store.cancel_pending_launch();
        assert!(path.is_dir());
    }
}
