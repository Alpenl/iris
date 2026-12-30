//! Resource budgets enforced for both static compilation and sandboxed execution.
use std::time::Duration;

/// Hard resource and execution limits enforced by the sandboxed JS VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Maximum UTF-8 byte length of input script source accepted by `CompiledModule::compile`.
    pub max_source_bytes: usize,
    /// Maximum interpreter evaluation steps per invocation.
    pub max_steps: u64,
    /// Maximum nested JS call frame depth.
    pub max_call_depth: usize,
    /// Maximum accounted VM heap bytes retained by an instance.
    pub max_heap_bytes: usize,
    /// Maximum UTF-8 byte length of any single string produced or received.
    pub max_string_bytes: usize,
    /// Maximum number of entries in any single array, object, or regex split result.
    pub max_collection_len: usize,
    /// Maximum host side-effect commands (`run_command`, `toast`) per invocation.
    pub max_commands: usize,
    /// Maximum live callbacks registered by a single rendered panel/viewer.
    pub max_callbacks: usize,
    /// Wall-clock deadline per invocation.
    pub timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_source_bytes: 1024 * 1024,
            max_steps: 100_000,
            max_call_depth: 64,
            max_heap_bytes: 4 * 1024 * 1024,
            max_string_bytes: 256 * 1024,
            max_collection_len: 4096,
            max_commands: 64,
            max_callbacks: 256,
            timeout: Duration::from_secs(2),
        }
    }
}
