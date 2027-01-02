//! Sandboxed host bridge, per-(window, load) media state, and isolated JS executor
//! for verified `entry: "plugin.js"` packages.
//!
//! All execution runs on the existing `Runner`/`Lane` (`ThreadRole::PluginPoolWorker`)
//! with zero additional threads, zero Wasmtime initialization for pure script packages,
//! fail-closed capability checks, and transactional side-effect staging.

use crate::{
    grants::Scope,
    install::{
        InstallError, InstallStore, InstalledPackage, ReleaseVerifier, SelectedRelease,
        VerifiedSource, read_zip_entry_exact,
    },
    manifest::{ManifestIndex, PackageEntry, Registration, SCRIPT_ENTRY, supports_viewer},
    session::{Session, SessionId},
    webdav::{SourceInput, SourceOutput},
};
use iris_api::v2::{
    CHUNK_LIMIT, Capability, ErrorCode, HostCommand, VIEWER_MAX_BYTES, VIEWER_MAX_READS, ViewerSpec,
};
use iris_base::{
    rt::{CancelToken, Deadline},
    text::{has_control_or_bidi, has_disallowed_multiline_char, has_unsafe_line_char},
};
use iris_core::resource::{ReadError, ReadPurpose, ReadScope};
pub use iris_script::{
    CallbackId, CompiledModule, ControlAction, ControlDescriptor, EntryExport, HostError, Limits,
    PanelOutput, ScriptError, ViewerBlock, ViewerOutput,
};
use iris_script::{HostBridge, ScriptInstance};
use serde_json::Value as JsonValue;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::{self, Cursor},
    sync::{
        Arc, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Instant,
};
use zip::ZipArchive;

const MAX_STATE_SCOPES: usize = 256;
const MAX_STATE_KEYS: usize = 64;
const MAX_STATE_KEY_BYTES: usize = 128;
const MAX_STATE_VALUE_BYTES: usize = 16 * 1024;
const MAX_VIEWER_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_TOAST_BYTES: usize = 1024;
const MAX_CONTROL_ID_CHARS: usize = 80;
const MAX_CONTROL_LABEL_CHARS: usize = 120;
const MAX_CONTROL_TEXT_CHARS: usize = 256;
const TRUST_POLL_MASK: usize = 63;

/// Scopes temporary script media state to one `(window_id, load_gen)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MediaStateKey {
    pub window_id: u64,
    pub load_gen: u64,
}

impl MediaStateKey {
    pub const fn new(window_id: u64, load_gen: u64) -> Self {
        Self {
            window_id,
            load_gen,
        }
    }

    pub const fn from_scope(scope: Scope) -> Option<Self> {
        match scope {
            Scope::Normal { window, media, .. } if window != 0 && media != 0 => Some(Self {
                window_id: window,
                load_gen: media,
            }),
            _ => None,
        }
    }
}

type StateMap = BTreeMap<String, BTreeMap<MediaStateKey, BTreeMap<String, JsonValue>>>;

#[inline]
fn lower_id(id: &str) -> Cow<'_, str> {
    if id.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(id.to_ascii_lowercase())
    } else {
        Cow::Borrowed(id)
    }
}

/// Thread-safe, bounded per-`(plugin_id, window_id, load_gen)` temporary media state store.
#[derive(Clone, Default)]
pub struct MediaStateStore {
    inner: Arc<RwLock<StateMap>>,
}

impl MediaStateStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, StateMap> {
        self.inner.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, StateMap> {
        self.inner.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn retain_keys(&self, mut keep: impl FnMut(&str, MediaStateKey) -> bool) {
        self.write().retain(|owner, scopes| {
            scopes.retain(|&k, _| keep(owner, k));
            !scopes.is_empty()
        });
    }

    pub fn get(&self, plugin_id: &str, key: MediaStateKey, state_key: &str) -> Option<JsonValue> {
        let id = lower_id(plugin_id);
        self.read()
            .get(id.as_ref())
            .and_then(|s| s.get(&key))
            .and_then(|e| e.get(state_key))
            .cloned()
    }

    pub fn snapshot(&self, plugin_id: &str, key: MediaStateKey) -> BTreeMap<String, JsonValue> {
        let id = lower_id(plugin_id);
        self.read()
            .get(id.as_ref())
            .and_then(|s| s.get(&key))
            .cloned()
            .unwrap_or_default()
    }

    pub fn clear_window(&self, window_id: u64) {
        self.retain_keys(|_, key| key.window_id != window_id);
    }

    pub fn clear_load(&self, window_id: u64, load_gen: u64) {
        self.retain_keys(|_, key| !(key.window_id == window_id && key.load_gen == load_gen));
    }

    pub fn advance_load(&self, window_id: u64, new_load_gen: u64) {
        self.retain_keys(|_, key| key.window_id != window_id || key.load_gen == new_load_gen);
    }

    pub fn clear_plugin(&self, plugin_id: &str) {
        self.write().remove(lower_id(plugin_id).as_ref());
    }

    pub fn clear_plugin_window(&self, plugin_id: &str, window_id: u64) {
        let id = lower_id(plugin_id);
        let mut map = self.write();
        if let Some(scopes) = map.get_mut(id.as_ref()) {
            scopes.retain(|k, _| k.window_id != window_id);
            if scopes.is_empty() {
                map.remove(id.as_ref());
            }
        }
    }

    pub fn clear_plugin_load(&self, plugin_id: &str, key: MediaStateKey) {
        let id = lower_id(plugin_id);
        let mut map = self.write();
        if let Some(scopes) = map.get_mut(id.as_ref()) {
            scopes.remove(&key);
            if scopes.is_empty() {
                map.remove(id.as_ref());
            }
        }
    }

    pub(crate) fn apply_delta(
        &self,
        plugin_id: &str,
        key: MediaStateKey,
        writes: BTreeMap<String, JsonValue>,
    ) -> Result<(), ErrorCode> {
        if writes.is_empty() {
            return Ok(());
        }
        for (k, v) in &writes {
            validate_state_entry(k, v).map_err(|_| ErrorCode::QuotaExceeded)?;
        }
        let id = lower_id(plugin_id);
        let mut map = self.write();
        if let Some(existing) = map.get_mut(id.as_ref()).and_then(|s| s.get_mut(&key)) {
            let added = writes
                .keys()
                .filter(|k| !existing.contains_key(k.as_str()))
                .count();
            if existing.len().saturating_add(added) > MAX_STATE_KEYS {
                return Err(ErrorCode::QuotaExceeded);
            }
            existing.extend(writes);
            return Ok(());
        }
        if writes.len() > MAX_STATE_KEYS
            || map.values().map(BTreeMap::len).sum::<usize>() >= MAX_STATE_SCOPES
        {
            return Err(ErrorCode::QuotaExceeded);
        }
        map.entry(id.into_owned()).or_default().insert(key, writes);
        Ok(())
    }
}

/// Map a host command identifier invoked via `commands.run(id)` to its required capability.
pub fn required_command_capability(command_id: &str) -> Result<Capability, HostError> {
    match command_id {
        "bookmark.add" => Ok(Capability::Annotations),
        "playback.toggle" | "playback.play" | "playback.pause" | "playback.seek" => {
            Ok(Capability::ControlPlayback)
        }
        _ => Err(HostError::PermissionDenied(format!(
            "unknown or unauthorized host command `{command_id}`"
        ))),
    }
}

#[inline]
const fn cap_bit(capability: Capability) -> u64 {
    let idx = capability as u32;
    debug_assert!(idx < 64);
    1u64 << idx
}

/// Host-owned set of approved capabilities exposed to one script invocation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionGrant {
    capabilities: BTreeSet<Capability>,
    mask: u64,
}

impl PermissionGrant {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn from_session(
        index: &ManifestIndex,
        owner: &Registration,
        session: &Session,
        requested: &[Capability],
    ) -> Result<Self, ErrorCode> {
        let manifest = index.get(owner).ok_or(ErrorCode::StaleHandle)?;
        if !session.is_enabled(owner) {
            return Err(ErrorCode::Denied);
        }
        Ok(Self::from_capabilities(requested.iter().copied().filter(
            |&cap| manifest.permissions.contains(&cap) && session.allows(owner, cap),
        )))
    }

    pub fn from_capabilities(caps: impl IntoIterator<Item = Capability>) -> Self {
        let mut capabilities = BTreeSet::new();
        let mut mask = 0u64;
        for cap in caps {
            capabilities.insert(cap);
            mask |= cap_bit(cap);
        }
        Self { capabilities, mask }
    }

    #[inline]
    pub fn allows(&self, capability: Capability) -> bool {
        (self.mask & cap_bit(capability)) != 0
    }

    #[inline]
    pub(crate) fn is_subset(&self, other: &Self) -> bool {
        (self.mask & !other.mask) == 0
    }

    pub fn allows_toast(&self) -> bool {
        self.allows(Capability::Notifications)
    }

    pub fn allows_media_state(&self) -> bool {
        self.allows(Capability::ReadState)
    }

    pub fn allows_read_selected_resource(&self) -> bool {
        self.allows(Capability::ReadSelectedResource)
    }

    pub fn allows_command(&self, command_id: &str) -> Result<Capability, HostError> {
        let required = required_command_capability(command_id)?;
        if self.allows(required) {
            Ok(required)
        } else {
            Err(HostError::PermissionDenied(format!(
                "command `{command_id}` requires capability `{required:?}`"
            )))
        }
    }

    pub fn capabilities(&self) -> &BTreeSet<Capability> {
        &self.capabilities
    }
}

/// Host side effects emitted by a validated script execution.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptEffects {
    pub toasts: Vec<String>,
    pub commands: Vec<String>,
}

impl ScriptEffects {
    pub fn is_empty(&self) -> bool {
        self.toasts.is_empty() && self.commands.is_empty()
    }

    pub fn toast_commands(&self) -> Vec<HostCommand> {
        self.toasts
            .iter()
            .cloned()
            .map(|message| HostCommand::ShowToast { message })
            .collect()
    }
}

/// Failure returned by host policy checks or sandboxed script execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptRuntimeError {
    Host(ErrorCode),
    PermissionDenied(String),
    Script(ScriptError),
}

impl ScriptRuntimeError {
    pub fn error_code(&self) -> ErrorCode {
        match self {
            Self::Host(code) => *code,
            Self::PermissionDenied(_) => ErrorCode::Denied,
            Self::Script(err) => match err {
                ScriptError::Cancelled | ScriptError::Host(HostError::Cancelled) => {
                    ErrorCode::Cancelled
                }
                ScriptError::Timeout { .. } | ScriptError::Host(HostError::Timeout) => {
                    ErrorCode::Timeout
                }
                ScriptError::Closed | ScriptError::UnknownCallback { .. } => ErrorCode::StaleHandle,
                ScriptError::SourceTooLarge { .. }
                | ScriptError::StepLimitExceeded { .. }
                | ScriptError::CallDepthExceeded { .. }
                | ScriptError::HeapLimitExceeded { .. }
                | ScriptError::StringLimitExceeded { .. }
                | ScriptError::CollectionLimitExceeded { .. }
                | ScriptError::CommandLimitExceeded { .. }
                | ScriptError::CallbackLimitExceeded { .. }
                | ScriptError::Host(HostError::LimitExceeded(_)) => ErrorCode::QuotaExceeded,
                ScriptError::ForbiddenSyntax { .. }
                | ScriptError::ForbiddenGlobal { .. }
                | ScriptError::ForbiddenProperty { .. }
                | ScriptError::Host(HostError::PermissionDenied(_)) => ErrorCode::Denied,
                ScriptError::MissingExport { .. }
                | ScriptError::Host(HostError::Unavailable(_)) => ErrorCode::Unsupported,
                ScriptError::Host(HostError::Internal(_)) => ErrorCode::Internal,
                _ => ErrorCode::InvalidArgument,
            },
        }
    }

    pub fn is_permission_denied(&self) -> bool {
        matches!(
            self,
            Self::Host(ErrorCode::Denied)
                | Self::PermissionDenied(_)
                | Self::Script(ScriptError::Host(HostError::PermissionDenied(_)))
        )
    }

    pub fn is_sandbox_trap(&self) -> bool {
        matches!(
            self,
            Self::Script(
                ScriptError::StepLimitExceeded { .. }
                    | ScriptError::CallDepthExceeded { .. }
                    | ScriptError::HeapLimitExceeded { .. }
                    | ScriptError::StringLimitExceeded { .. }
                    | ScriptError::CollectionLimitExceeded { .. }
                    | ScriptError::CommandLimitExceeded { .. }
                    | ScriptError::CallbackLimitExceeded { .. }
                    | ScriptError::Timeout { .. }
                    | ScriptError::ForbiddenSyntax { .. }
                    | ScriptError::ForbiddenGlobal { .. }
                    | ScriptError::ForbiddenProperty { .. }
            )
        )
    }

    pub fn is_rejected_late(&self) -> bool {
        matches!(
            self,
            Self::Host(ErrorCode::StaleHandle | ErrorCode::Cancelled)
                | Self::Script(
                    ScriptError::Closed
                        | ScriptError::UnknownCallback { .. }
                        | ScriptError::Cancelled
                )
        )
    }

    /// Fatal execution errors that require tearing down the owning lane and
    /// worker session. Local single-call cancellation is intentionally excluded
    /// so dropping one `ScriptPending` or cancelling one `Call` never faults
    /// sibling work or session grants.
    pub(crate) fn should_fault_lane(&self) -> bool {
        matches!(
            self,
            Self::Host(ErrorCode::Timeout | ErrorCode::Internal)
                | Self::Script(ScriptError::Closed)
        ) || (self.is_sandbox_trap()
            && !matches!(
                self,
                Self::Script(
                    ScriptError::CommandLimitExceeded { .. }
                        | ScriptError::CallbackLimitExceeded { .. }
                )
            ))
    }

    /// Errors where an in-flight JS execution was interrupted without faulting
    /// the lane: drop only the cached VM instance so torn module state cannot
    /// leak into subsequent calls on the same live lane.
    pub(crate) fn should_reset_cached_instance(&self) -> bool {
        matches!(
            self,
            Self::Host(ErrorCode::Cancelled) | Self::Script(ScriptError::Cancelled)
        )
    }
}

impl From<ErrorCode> for ScriptRuntimeError {
    fn from(code: ErrorCode) -> Self {
        Self::Host(code)
    }
}

impl From<ScriptError> for ScriptRuntimeError {
    fn from(err: ScriptError) -> Self {
        match err {
            ScriptError::Host(HostError::PermissionDenied(msg)) => Self::PermissionDenied(msg),
            ScriptError::Host(HostError::Cancelled) | ScriptError::Cancelled => {
                Self::Host(ErrorCode::Cancelled)
            }
            ScriptError::Host(HostError::Timeout) => Self::Host(ErrorCode::Timeout),
            other => Self::Script(other),
        }
    }
}

impl fmt::Display for ScriptRuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host(code) => write!(f, "script host error: {code:?}"),
            Self::PermissionDenied(reason) => write!(f, "permission denied: {reason}"),
            Self::Script(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for ScriptRuntimeError {}

/// Live token binding a rendered script panel to its exact
/// `(session_id, window_id, view_id, load_gen, release, render_generation)`.
#[derive(Clone)]
pub struct ScriptSessionToken {
    session_id: SessionId,
    window_id: u64,
    view_id: u64,
    load_gen: u64,
    release_id: String,
    release_version: String,
    release_sha256: [u8; 32],
    render_generation: u64,
    worker: CancelToken,
    closed: Arc<AtomicBool>,
}

impl fmt::Debug for ScriptSessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptSessionToken")
            .field("window_id", &self.window_id)
            .field("view_id", &self.view_id)
            .field("load_gen", &self.load_gen)
            .field("release_id", &self.release_id)
            .field("release_version", &self.release_version)
            .field("render_generation", &self.render_generation)
            .field("live", &self.is_live())
            .finish()
    }
}

impl ScriptSessionToken {
    pub(crate) fn new(
        session_id: SessionId,
        scope: Scope,
        selected: &SelectedRelease,
        render_generation: u64,
        worker: CancelToken,
        closed: Arc<AtomicBool>,
    ) -> Result<Self, ErrorCode> {
        let Scope::Normal {
            window,
            view,
            media,
            ..
        } = scope
        else {
            return Err(ErrorCode::Denied);
        };
        Ok(Self {
            session_id,
            window_id: window,
            view_id: view,
            load_gen: media,
            release_id: selected.id().to_owned(),
            release_version: selected.version().to_owned(),
            release_sha256: selected.sha256(),
            render_generation,
            worker,
            closed,
        })
    }

    pub fn window_id(&self) -> u64 {
        self.window_id
    }
    pub fn view_id(&self) -> u64 {
        self.view_id
    }
    pub fn load_gen(&self) -> u64 {
        self.load_gen
    }
    pub fn release_id(&self) -> &str {
        &self.release_id
    }
    pub fn release_version(&self) -> &str {
        &self.release_version
    }
    pub fn release_sha256(&self) -> [u8; 32] {
        self.release_sha256
    }
    pub fn render_generation(&self) -> u64 {
        self.render_generation
    }

    pub fn is_live(&self) -> bool {
        !self.closed.load(Ordering::Acquire) && !self.worker.is_cancelled()
    }

    pub fn matches(&self, session: &Session, selected: &SelectedRelease, scope: Scope) -> bool {
        self.is_live()
            && self.session_id.belongs_to(session)
            && !selected.suspended()
            && selected.id() == self.release_id
            && selected.version() == self.release_version
            && selected.sha256() == self.release_sha256
            && matches!(
                scope,
                Scope::Normal { window, view, media, .. }
                    if window == self.window_id && view == self.view_id && media == self.load_gen
            )
    }

    pub(crate) fn close_now(&self) {
        self.closed.store(true, Ordering::Release);
        self.worker.cancel();
    }

    pub(crate) fn worker(&self) -> &CancelToken {
        &self.worker
    }
}

#[derive(Clone, Debug)]
pub struct ScriptPanelRender {
    pub output: PanelOutput,
    pub effects: ScriptEffects,
    pub session_token: ScriptSessionToken,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptViewerResult {
    pub output: ViewerOutput,
    pub effects: ScriptEffects,
}

type ReadFn = Box<dyn FnMut(u64, usize) -> Result<Vec<u8>, ReadError> + Send>;
type TrustCheck = Box<dyn Fn() -> Result<(), HostError> + Send>;

pub(crate) struct ScriptViewerReader {
    bounds: ReadScope,
    size: u64,
    extension: Option<String>,
    locator: Option<String>,
    spec: ViewerSpec,
    reader: ReadFn,
    calls: usize,
    bytes: usize,
    offset: u64,
    matched_prefix: bool,
}

impl ScriptViewerReader {
    pub(crate) fn new(
        size: u64,
        deadline: Instant,
        extension: Option<String>,
        locator: Option<String>,
        spec: ViewerSpec,
        reader: ReadFn,
    ) -> Result<Self, ErrorCode> {
        let bounds = ReadScope::new(size, ReadPurpose::Open, 0..size, deadline, Instant::now())
            .map_err(|_| ErrorCode::Timeout)?;
        Ok(Self {
            bounds,
            size,
            extension,
            locator,
            spec,
            reader,
            calls: 0,
            bytes: 0,
            offset: 0,
            matched_prefix: false,
        })
    }

    pub(crate) fn locator(&self) -> Option<&str> {
        self.locator.as_deref()
    }

    fn read_text(
        &mut self,
        max_bytes: usize,
        check_live: &dyn Fn() -> Result<(), HostError>,
    ) -> Result<String, HostError> {
        if max_bytes == 0 {
            return Err(HostError::InvalidArgument(
                "readText maxBytes must be positive".into(),
            ));
        }
        let budget_left = VIEWER_MAX_BYTES.saturating_sub(self.bytes);
        if budget_left == 0 {
            return Err(HostError::LimitExceeded(
                "viewer byte budget exhausted".into(),
            ));
        }
        let want =
            (max_bytes.min(budget_left) as u64).min(self.size.saturating_sub(self.offset)) as usize;
        if want == 0 {
            if !self.matched_prefix && !self.spec.matches(self.extension.as_deref(), &[]) {
                return Err(HostError::PermissionDenied(
                    "selected resource does not match viewer declaration".into(),
                ));
            }
            self.matched_prefix = true;
            return Ok(String::new());
        }
        let mut collected = Vec::with_capacity(want.min(CHUNK_LIMIT));
        while collected.len() < want {
            check_live()?;
            self.bounds
                .check(Instant::now())
                .map_err(|_| HostError::Timeout)?;
            if self.calls >= VIEWER_MAX_READS {
                return Err(HostError::LimitExceeded(
                    "viewer read count limit exceeded".into(),
                ));
            }
            let chunk_len = (want - collected.len()).min(CHUNK_LIMIT);
            self.bounds
                .select(self.offset, chunk_len)
                .map_err(|_| HostError::LimitExceeded("viewer byte range out of bounds".into()))?;
            self.calls += 1;
            self.bytes += chunk_len;
            let chunk = (self.reader)(self.offset, chunk_len).map_err(|err| match err {
                ReadError::Changed | ReadError::Expired | ReadError::Revoked => {
                    HostError::Cancelled
                }
                ReadError::Denied => HostError::PermissionDenied("resource read denied".into()),
                ReadError::InvalidRange => HostError::InvalidArgument("invalid byte range".into()),
                ReadError::LimitExceeded => {
                    HostError::LimitExceeded("resource read limit exceeded".into())
                }
                ReadError::Transport | ReadError::InvalidResponse => {
                    HostError::Internal("resource read I/O failure".into())
                }
            })?;
            if chunk.len() != chunk_len {
                return Err(HostError::Internal(
                    "short read from selected resource".into(),
                ));
            }
            check_live()?;
            if !self.matched_prefix {
                if !self.spec.matches(self.extension.as_deref(), &chunk) {
                    return Err(HostError::PermissionDenied(
                        "selected resource header does not match viewer declaration".into(),
                    ));
                }
                self.matched_prefix = true;
            }
            self.offset += chunk_len as u64;
            collected.extend_from_slice(&chunk);
        }
        let truncated = self.offset < self.size;
        String::from_utf8(collected).or_else(|err| {
            let valid = err.utf8_error().valid_up_to();
            if truncated && err.utf8_error().error_len().is_none() && valid > 0 {
                let bytes = err.into_bytes();
                self.offset = self.offset.saturating_sub((bytes.len() - valid) as u64);
                String::from_utf8(bytes[..valid].to_vec())
                    .map_err(|_| HostError::InvalidArgument("invalid UTF-8 text".into()))
            } else {
                Err(HostError::InvalidArgument(
                    "selected resource is not valid UTF-8 text".into(),
                ))
            }
        })
    }
}

/// Host capability bridge enforcing grants, budgets, cancellation, deadline,
/// trust checks, and transactional side-effect staging for one script call.
pub struct ScriptHostBridge {
    grants: PermissionGrant,
    cancel: CancelToken,
    worker: CancelToken,
    deadline: Deadline,
    max_commands: usize,
    command_count: usize,
    media_key: Option<MediaStateKey>,
    initial_media: BTreeMap<String, JsonValue>,
    staged_media: BTreeMap<String, JsonValue>,
    staged_new_keys: usize,
    toasts: Vec<String>,
    commands: Vec<String>,
    viewer: Option<ScriptViewerReader>,
    fast_trust_check: Option<TrustCheck>,
    disk_trust_check: Option<TrustCheck>,
    cancel_polls: AtomicUsize,
}

impl ScriptHostBridge {
    pub fn new(
        grants: PermissionGrant,
        cancel: CancelToken,
        worker: CancelToken,
        deadline: Deadline,
        max_commands: usize,
        media_key: Option<MediaStateKey>,
        initial_media: BTreeMap<String, JsonValue>,
    ) -> Self {
        Self {
            grants,
            cancel,
            worker,
            deadline,
            max_commands,
            command_count: 0,
            media_key,
            initial_media,
            staged_media: BTreeMap::new(),
            staged_new_keys: 0,
            toasts: Vec::new(),
            commands: Vec::new(),
            viewer: None,
            fast_trust_check: None,
            disk_trust_check: None,
            cancel_polls: AtomicUsize::new(0),
        }
    }

    pub fn into_parts(self) -> (ScriptEffects, BTreeMap<String, JsonValue>) {
        (
            ScriptEffects {
                toasts: self.toasts,
                commands: self.commands,
            },
            self.staged_media,
        )
    }

    pub(crate) fn viewer_matched_prefix(&self) -> bool {
        self.viewer
            .as_ref()
            .is_some_and(|v| v.matched_prefix || v.spec.prefix_len() == 0)
    }

    fn check_live_full(&self) -> Result<(), HostError> {
        check_live_parts(
            &self.cancel,
            &self.worker,
            self.deadline,
            self.fast_trust_check.as_deref(),
            self.disk_trust_check.as_deref(),
        )
    }

    fn check_command_budget(&mut self) -> Result<(), HostError> {
        if self.command_count >= self.max_commands {
            return Err(HostError::LimitExceeded(format!(
                "script exceeded host command budget ({})",
                self.max_commands
            )));
        }
        self.command_count += 1;
        Ok(())
    }

    fn check_media_access(&self) -> Result<(), HostError> {
        let poll = self.cancel_polls.fetch_add(1, Ordering::Relaxed);
        let disk = ((poll & TRUST_POLL_MASK) == 0)
            .then_some(self.disk_trust_check.as_deref())
            .flatten();
        check_live_parts(
            &self.cancel,
            &self.worker,
            self.deadline,
            self.fast_trust_check.as_deref(),
            disk,
        )?;
        if !self.grants.allows_media_state() {
            return Err(HostError::PermissionDenied(
                "media_state requires capability `read_state`".into(),
            ));
        }
        if self.media_key.is_none() {
            return Err(HostError::Unavailable(
                "media_state requires an active media load".into(),
            ));
        }
        Ok(())
    }
}

#[inline]
fn check_live_parts(
    cancel: &CancelToken,
    worker: &CancelToken,
    deadline: Deadline,
    fast_trust: Option<&(dyn Fn() -> Result<(), HostError> + Send)>,
    disk_trust: Option<&(dyn Fn() -> Result<(), HostError> + Send)>,
) -> Result<(), HostError> {
    if cancel.is_cancelled() || worker.is_cancelled() {
        return Err(HostError::Cancelled);
    }
    if deadline.is_expired() {
        return Err(HostError::Timeout);
    }
    if let Some(check) = fast_trust {
        check()?;
    }
    if let Some(check) = disk_trust {
        check()?;
    }
    Ok(())
}

impl HostBridge for ScriptHostBridge {
    fn run_command(&mut self, id: &str) -> Result<(), HostError> {
        self.check_live_full()?;
        self.grants.allows_command(id)?;
        self.check_command_budget()?;
        self.commands.push(id.to_owned());
        Ok(())
    }

    fn media_get(&mut self, key: &str) -> Result<Option<JsonValue>, HostError> {
        self.check_media_access()?;
        validate_state_key(key)?;
        Ok(self
            .staged_media
            .get(key)
            .or_else(|| self.initial_media.get(key))
            .cloned())
    }

    fn media_set(&mut self, key: &str, value: JsonValue) -> Result<(), HostError> {
        self.check_media_access()?;
        validate_state_entry(key, &value)?;
        if let Some(existing) = self.staged_media.get_mut(key) {
            *existing = value;
            return Ok(());
        }
        let is_new = !self.initial_media.contains_key(key);
        if self.initial_media.len() + self.staged_new_keys + usize::from(is_new) > MAX_STATE_KEYS {
            return Err(HostError::LimitExceeded(format!(
                "media_state exceeded key limit ({MAX_STATE_KEYS})"
            )));
        }
        self.staged_new_keys += usize::from(is_new);
        self.staged_media.insert(key.to_owned(), value);
        Ok(())
    }

    fn toast(&mut self, text: &str) -> Result<(), HostError> {
        self.check_live_full()?;
        if !self.grants.allows_toast() {
            return Err(HostError::PermissionDenied(
                "show_toast requires capability `notifications`".into(),
            ));
        }
        if text.trim().is_empty() || text.len() > MAX_TOAST_BYTES || has_control_or_bidi(text) {
            return Err(HostError::InvalidArgument(
                "toast text must be non-empty single-line text within 1024 bytes".into(),
            ));
        }
        self.check_command_budget()?;
        self.toasts.push(text.to_owned());
        Ok(())
    }

    fn read_text(&mut self, max_bytes: usize) -> Result<String, HostError> {
        self.check_live_full()?;
        if !self.grants.allows_read_selected_resource() {
            return Err(HostError::PermissionDenied(
                "readText requires capability `read_selected_resource`".into(),
            ));
        }
        let viewer = self.viewer.as_mut().ok_or_else(|| {
            HostError::PermissionDenied(
                "no authorized selected resource bound to this invocation".into(),
            )
        })?;
        let (c, w, d, f, dk) = (
            &self.cancel,
            &self.worker,
            self.deadline,
            self.fast_trust_check.as_deref(),
            self.disk_trust_check.as_deref(),
        );
        viewer.read_text(max_bytes, &|| check_live_parts(c, w, d, f, dk))
    }

    fn check_cancelled(&self) -> Result<(), HostError> {
        let check =
            ((self.cancel_polls.fetch_add(1, Ordering::Relaxed) + 1) & TRUST_POLL_MASK) == 0;
        let fast = check.then_some(self.fast_trust_check.as_deref()).flatten();
        let disk = check.then_some(self.disk_trust_check.as_deref()).flatten();
        check_live_parts(&self.cancel, &self.worker, self.deadline, fast, disk)
    }
}

#[inline]
fn validate_state_key(key: &str) -> Result<(), HostError> {
    if key.is_empty() || key.len() > MAX_STATE_KEY_BYTES || has_control_or_bidi(key) {
        return Err(HostError::InvalidArgument("invalid media_state key".into()));
    }
    Ok(())
}

struct BoundedByteCounter {
    used: usize,
    limit: usize,
}

impl io::Write for BoundedByteCounter {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.used = self.used.saturating_add(buf.len());
        if self.used > self.limit {
            return Err(io::Error::other("state value limit exceeded"));
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn validate_state_entry(key: &str, value: &JsonValue) -> Result<(), HostError> {
    validate_state_key(key)?;
    let fast_ok = match value {
        JsonValue::Null | JsonValue::Bool(_) | JsonValue::Number(_) => true,
        JsonValue::String(s) => {
            s.len().saturating_mul(6).saturating_add(2) <= MAX_STATE_VALUE_BYTES
        }
        JsonValue::Array(_) | JsonValue::Object(_) => false,
    };
    if !fast_ok {
        let mut counter = BoundedByteCounter {
            used: 0,
            limit: MAX_STATE_VALUE_BYTES,
        };
        serde_json::to_writer(&mut counter, value).map_err(|_| {
            HostError::LimitExceeded("media_state value exceeded 16 KiB limit".into())
        })?;
    }
    Ok(())
}

fn is_valid_single_line(s: &str, max_chars: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= max_chars && !has_unsafe_line_char(s)
}

fn is_valid_token_str(s: &str) -> bool {
    s.trim().len() == s.len() && is_valid_single_line(s, MAX_CONTROL_ID_CHARS)
}

fn ensure_ctrl(ok: bool, reason: impl FnOnce() -> String) -> Result<(), ScriptRuntimeError> {
    if ok {
        Ok(())
    } else {
        Err(ScriptError::InvalidControl { reason: reason() }.into())
    }
}

fn ensure_out(ok: bool, reason: &str) -> Result<(), ScriptRuntimeError> {
    if ok {
        Ok(())
    } else {
        Err(ScriptError::InvalidOutput {
            reason: reason.into(),
        }
        .into())
    }
}

fn validate_controls(controls: &[ControlDescriptor]) -> Result<(), ScriptRuntimeError> {
    let mut ids = BTreeSet::new();
    for c in controls {
        let id = c.id.as_str();
        ensure_ctrl(is_valid_token_str(id) && ids.insert(id), || {
            format!("invalid or duplicate control id `{id}`")
        })?;
        ensure_ctrl(is_valid_token_str(&c.role), || {
            format!("invalid role on control `{id}`")
        })?;
        ensure_ctrl(
            is_valid_single_line(&c.label, MAX_CONTROL_LABEL_CHARS),
            || format!("invalid accessible label on control `{id}`"),
        )?;
        if let ControlAction::Command(cmd) = &c.action {
            ensure_ctrl(is_valid_token_str(cmd), || {
                format!("invalid command on control `{id}`")
            })?;
        }
        for (field, opt) in [("description", &c.description), ("value", &c.value)] {
            if let Some(t) = opt {
                ensure_ctrl(
                    t.chars().count() <= MAX_CONTROL_TEXT_CHARS && !has_control_or_bidi(t),
                    || format!("invalid {field} on control `{id}`"),
                )?;
            }
        }
    }
    Ok(())
}

fn validate_panel_output(output: &PanelOutput) -> Result<(), ScriptRuntimeError> {
    ensure_out(
        output
            .title
            .as_deref()
            .is_none_or(|t| is_valid_single_line(t, MAX_CONTROL_LABEL_CHARS)),
        "invalid panel title",
    )?;
    ensure_out(
        output.layout.iter().all(|slot| is_valid_token_str(slot)),
        "invalid panel layout slot",
    )?;
    validate_controls(&output.controls)
}

fn validate_viewer_output(output: &ViewerOutput) -> Result<(), ScriptRuntimeError> {
    ensure_out(
        output
            .title
            .as_deref()
            .is_none_or(|t| is_valid_single_line(t, MAX_CONTROL_LABEL_CHARS)),
        "invalid viewer title",
    )?;
    let mut total_block_bytes = 0usize;
    for block in &output.blocks {
        ensure_out(is_valid_token_str(&block.kind), "invalid viewer block kind")?;
        ensure_out(
            !has_disallowed_multiline_char(&block.text),
            "invalid viewer block text",
        )?;
        total_block_bytes = total_block_bytes
            .saturating_add(block.kind.len())
            .saturating_add(block.text.len());
        if total_block_bytes > MAX_VIEWER_OUTPUT_BYTES {
            return Err(ScriptError::Host(HostError::LimitExceeded(format!(
                "viewer output exceeded {MAX_VIEWER_OUTPUT_BYTES} byte limit"
            )))
            .into());
        }
    }
    validate_controls(&output.controls)
}

fn resolve_compiled_script<'a>(
    package: &'a InstalledPackage,
    limits: &Limits,
) -> Result<Cow<'a, CompiledModule>, ScriptRuntimeError> {
    if PackageEntry::from_manifest(package.manifest()) != Ok(PackageEntry::Script) {
        return Err(ErrorCode::Unsupported.into());
    }
    let max_bytes = limits
        .max_source_bytes
        .min(Limits::default().max_source_bytes);
    if let Some((compiled, source_len)) = package.compiled_script() {
        if source_len > max_bytes {
            return Err(ScriptError::SourceTooLarge {
                size: source_len,
                limit: max_bytes,
            }
            .into());
        }
        return Ok(Cow::Borrowed(compiled));
    }
    let mut archive = ZipArchive::new(Cursor::new(package.archive_bytes()))
        .map_err(|_| ErrorCode::InvalidArgument)?;
    let mut file = archive
        .by_name(SCRIPT_ENTRY)
        .map_err(|_| ErrorCode::InvalidArgument)?;
    let size = file.size() as usize;
    let bytes = read_zip_entry_exact(&mut file, max_bytes).map_err(|err| match err {
        InstallError::Limit => ScriptRuntimeError::from(ScriptError::SourceTooLarge {
            size,
            limit: max_bytes,
        }),
        _ => ScriptRuntimeError::from(ErrorCode::InvalidArgument),
    })?;
    let source = String::from_utf8(bytes).map_err(|_| ErrorCode::InvalidArgument)?;
    Ok(Cow::Owned(CompiledModule::compile(&source, limits)?))
}

pub(crate) struct ScriptExecution<T> {
    pub(crate) value: T,
    pub(crate) plugin_id: String,
    pub(crate) media_key: Option<MediaStateKey>,
    pub(crate) media_writes: BTreeMap<String, JsonValue>,
}

pub(crate) struct ScriptCallContext<'a> {
    pub(crate) identity: &'a SessionId,
    pub(crate) owner: &'a Registration,
    pub(crate) scope: Scope,
    pub(crate) selected: &'a SelectedRelease,
    pub(crate) worker: &'a CancelToken,
    pub(crate) cancel: &'a CancelToken,
    pub(crate) deadline: Deadline,
    pub(crate) grants: PermissionGrant,
    pub(crate) limits: Limits,
    pub(crate) initial_media: BTreeMap<String, JsonValue>,
}

struct ActiveScript {
    worker: CancelToken,
    owner: Registration,
    scope: Scope,
    source: VerifiedSource,
    digest: [u8; 32],
    granted: PermissionGrant,
    instance: ScriptInstance,
    render_generation: u64,
}

impl ActiveScript {
    fn matches(&self, package: &InstalledPackage, ctx: &ScriptCallContext<'_>) -> bool {
        !self.instance.is_closed()
            && self.worker.same_token(ctx.worker)
            && self.owner == *ctx.owner
            && self.scope == ctx.scope
            && self.source == *package.source()
            && self.digest == package.sha256()
            && self.granted.is_subset(&ctx.grants)
    }
}

pub(crate) struct ScriptExecutor {
    active: Option<ActiveScript>,
    closed_flag: Arc<AtomicBool>,
}

impl ScriptExecutor {
    pub(crate) fn new(closed_flag: Arc<AtomicBool>) -> Self {
        Self {
            active: None,
            closed_flag,
        }
    }

    pub(crate) fn close(&mut self) {
        self.closed_flag.store(true, Ordering::Release);
        self.close_cached_only();
    }

    fn build_bridge<T: ReleaseVerifier + Clone + Send + 'static>(
        ctx: &ScriptCallContext<'_>,
        store: InstallStore,
        selected: SelectedRelease,
        trust: T,
        viewer: Option<ScriptViewerReader>,
    ) -> ScriptHostBridge {
        let sel_fast = selected.clone();
        let mut bridge = ScriptHostBridge::new(
            ctx.grants.clone(),
            ctx.cancel.clone(),
            ctx.worker.clone(),
            ctx.deadline,
            ctx.limits.max_commands,
            MediaStateKey::from_scope(ctx.scope),
            ctx.initial_media.clone(),
        );
        bridge.fast_trust_check = Some(Box::new(move || {
            sel_fast.verify(&trust).map_err(|_| {
                HostError::PermissionDenied("plugin release untrusted or revoked".into())
            })
        }));
        bridge.disk_trust_check = Some(Box::new(move || {
            store
                .verify_selection_live(&selected)
                .map_err(|_| HostError::Cancelled)
        }));
        bridge.viewer = viewer;
        bridge
    }

    fn prepare(
        &mut self,
        package: &InstalledPackage,
        ctx: &ScriptCallContext<'_>,
        bridge: &mut ScriptHostBridge,
    ) -> Result<&mut ActiveScript, ScriptRuntimeError> {
        if self.closed_flag.load(Ordering::Acquire) || ctx.worker.is_cancelled() {
            self.close();
            return Err(ScriptError::Closed.into());
        }
        if !self
            .active
            .as_ref()
            .is_some_and(|a| a.matches(package, ctx))
        {
            self.close_cached_only();
            let lim = effective_limits(ctx.limits, ctx.deadline);
            let module = resolve_compiled_script(package, &lim)?;
            let instance = ScriptInstance::new(&module, lim, bridge)?;
            self.active = Some(ActiveScript {
                worker: ctx.worker.clone(),
                owner: ctx.owner.clone(),
                scope: ctx.scope,
                source: package.source().clone(),
                digest: package.sha256(),
                granted: ctx.grants.clone(),
                instance,
                render_generation: 0,
            });
        } else if let Some(active) = self.active.as_mut() {
            active.granted = ctx.grants.clone();
        }
        self.active
            .as_mut()
            .ok_or_else(|| ErrorCode::Internal.into())
    }

    fn finish_exec<V>(
        package: &InstalledPackage,
        ctx: &ScriptCallContext<'_>,
        bridge: ScriptHostBridge,
        build: impl FnOnce(ScriptEffects) -> V,
    ) -> ScriptExecution<V> {
        let (effects, media_writes) = bridge.into_parts();
        ScriptExecution {
            value: build(effects),
            plugin_id: package.manifest().id.clone(),
            media_key: MediaStateKey::from_scope(ctx.scope),
            media_writes,
        }
    }

    fn maybe_fault<V>(
        &mut self,
        res: Result<V, ScriptRuntimeError>,
    ) -> Result<V, ScriptRuntimeError> {
        res.inspect_err(|err| {
            if err.should_fault_lane() {
                self.close();
            } else if err.should_reset_cached_instance() {
                self.close_cached_only();
            }
        })
    }

    pub(crate) fn run_command<T: ReleaseVerifier + Clone + Send + 'static>(
        &mut self,
        package: &InstalledPackage,
        store: InstallStore,
        trust: T,
        ctx: &ScriptCallContext<'_>,
        entry: Option<EntryExport>,
    ) -> Result<ScriptExecution<ScriptEffects>, ScriptRuntimeError> {
        let mut bridge = Self::build_bridge(ctx, store, ctx.selected.clone(), trust, None);
        let res = self.prepare(package, ctx, &mut bridge).and_then(|active| {
            let target = match entry {
                Some(EntryExport::Panel | EntryExport::Open | EntryExport::Browse) => {
                    return Err(ErrorCode::Unsupported.into());
                }
                Some(explicit) => explicit,
                None if active.instance.has_entry(EntryExport::Run) => EntryExport::Run,
                None if active.instance.has_entry(EntryExport::Activate) => EntryExport::Activate,
                None => {
                    return Err(ScriptError::MissingExport {
                        name: EntryExport::Run.as_str().to_owned(),
                    }
                    .into());
                }
            };
            if target == EntryExport::Activate {
                active.instance.activate(&mut bridge)?;
            } else {
                active.instance.run(&mut bridge)?;
            }
            Ok(())
        });
        self.maybe_fault(res)?;
        Ok(Self::finish_exec(package, ctx, bridge, |effects| effects))
    }

    pub(crate) fn render_panel<T: ReleaseVerifier + Clone + Send + 'static>(
        &mut self,
        package: &InstalledPackage,
        store: InstallStore,
        trust: T,
        ctx: &ScriptCallContext<'_>,
    ) -> Result<ScriptExecution<ScriptPanelRender>, ScriptRuntimeError> {
        let mut bridge = Self::build_bridge(ctx, store, ctx.selected.clone(), trust, None);
        let res = self.prepare(package, ctx, &mut bridge).and_then(|active| {
            let output = active.instance.render_panel_output(&mut bridge)?;
            validate_panel_output(&output)?;
            active.render_generation = active.render_generation.saturating_add(1);
            Ok((output, active.render_generation))
        });
        let (output, render_generation) = self.maybe_fault(res)?;
        let session_token = ScriptSessionToken::new(
            ctx.identity.clone(),
            ctx.scope,
            ctx.selected,
            render_generation,
            ctx.worker.clone(),
            self.closed_flag.clone(),
        )?;
        Ok(Self::finish_exec(package, ctx, bridge, |effects| {
            ScriptPanelRender {
                output,
                effects,
                session_token,
            }
        }))
    }

    pub(crate) fn invoke_callback<T: ReleaseVerifier + Clone + Send + 'static>(
        &mut self,
        package: &InstalledPackage,
        store: InstallStore,
        trust: T,
        ctx: &ScriptCallContext<'_>,
        token: &ScriptSessionToken,
        callback_id: CallbackId,
    ) -> Result<ScriptExecution<ScriptEffects>, ScriptRuntimeError> {
        if self.closed_flag.load(Ordering::Acquire) || !token.is_live() {
            self.close();
            return Err(ScriptError::Closed.into());
        }
        let Some(active) = self.active.as_mut().filter(|a| a.matches(package, ctx)) else {
            self.close_cached_only();
            return Err(ScriptError::UnknownCallback { id: callback_id }.into());
        };
        active.granted = ctx.grants.clone();
        if active.render_generation != token.render_generation() {
            return Err(ScriptError::UnknownCallback { id: callback_id }.into());
        }
        let mut bridge = Self::build_bridge(ctx, store, ctx.selected.clone(), trust, None);
        let res = active
            .instance
            .invoke_callback(callback_id, &mut bridge)
            .map_err(ScriptRuntimeError::from);
        self.maybe_fault(res)?;
        Ok(Self::finish_exec(package, ctx, bridge, |effects| effects))
    }

    pub(crate) fn browse<T: ReleaseVerifier + Clone + Send + 'static>(
        &mut self,
        package: &InstalledPackage,
        store: InstallStore,
        trust: T,
        ctx: &ScriptCallContext<'_>,
        input: SourceInput,
    ) -> Result<ScriptExecution<SourceOutput>, ScriptRuntimeError> {
        self.close_cached_only();
        let mut bridge = Self::build_bridge(ctx, store, ctx.selected.clone(), trust, None);
        let limits = effective_limits(ctx.limits, ctx.deadline);
        let module = resolve_compiled_script(package, &limits)?;
        let mut instance = ScriptInstance::new(&module, limits, &mut bridge)?;
        let result = input.run(|request| {
            instance
                .browse(&request, &mut bridge)
                .map_err(|error| ScriptRuntimeError::from(error).error_code())
        });
        instance.close();
        let output = result?;
        Ok(Self::finish_exec(package, ctx, bridge, |_| output))
    }

    pub(crate) fn open_viewer<T: ReleaseVerifier + Clone + Send + 'static>(
        &mut self,
        package: &InstalledPackage,
        store: InstallStore,
        trust: T,
        ctx: &ScriptCallContext<'_>,
        viewer: ScriptViewerReader,
    ) -> Result<ScriptExecution<ScriptViewerResult>, ScriptRuntimeError> {
        self.close_cached_only();
        if !supports_viewer(package.manifest()) {
            return Err(ErrorCode::Denied.into());
        }
        let mut bridge = Self::build_bridge(ctx, store, ctx.selected.clone(), trust, Some(viewer));
        let lim = effective_limits(ctx.limits, ctx.deadline);
        let module = resolve_compiled_script(package, &lim)?;
        let mut instance = ScriptInstance::new(&module, lim, &mut bridge)?;
        let output = instance.open_viewer(&mut bridge);
        instance.close();
        let output = output?;
        if !bridge.viewer_matched_prefix() {
            return Err(ErrorCode::Unsupported.into());
        }
        validate_viewer_output(&output)?;
        Ok(Self::finish_exec(package, ctx, bridge, |effects| {
            ScriptViewerResult { output, effects }
        }))
    }

    fn close_cached_only(&mut self) {
        if let Some(mut active) = self.active.take() {
            active.instance.close();
        }
    }
}

impl Drop for ScriptExecutor {
    fn drop(&mut self) {
        self.close();
    }
}

fn effective_limits(mut limits: Limits, deadline: Deadline) -> Limits {
    limits.timeout = limits
        .timeout
        .min(deadline.instant().saturating_duration_since(Instant::now()));
    limits
}
