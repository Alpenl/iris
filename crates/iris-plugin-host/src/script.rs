//! Sandboxed host bridge, per-(window, load) media state, and isolated JS executor
//! for verified `entry: "plugin.js"` packages.
//!
//! All execution runs on the existing `Runner`/`Lane` (`ThreadRole::PluginPoolWorker`)
//! with zero additional threads, zero Wasmtime initialization for pure script packages,
//! fail-closed capability checks, and transactional side-effect staging.

use crate::{
    grants::Scope,
    install::{InstallStore, InstalledPackage, ReleaseVerifier, SelectedRelease, VerifiedSource},
    manifest::{ManifestIndex, PackageEntry, Registration, SCRIPT_ENTRY, supports_viewer},
    session::{Session, SessionId},
};
use iris_api::v2::{
    CHUNK_LIMIT, Capability, ErrorCode, HostCommand, VIEWER_MAX_BYTES, VIEWER_MAX_READS, ViewerSpec,
};
use iris_base::{
    bounded_json,
    rt::{CancelToken, Deadline},
    text::has_control_or_bidi,
};
use iris_core::resource::{ReadError, ReadPurpose, ReadScope};
pub use iris_script::{
    CallbackId, CompiledModule, ControlAction, ControlDescriptor, EntryExport, HostError, Limits,
    PanelOutput, ScriptError, ViewerBlock, ViewerOutput,
};
use iris_script::{HostBridge, ScriptInstance};
use serde_json::Value as JsonValue;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::{Cursor, Read},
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
const MAX_TOAST_BYTES: usize = 1024;
const MAX_CONTROL_ID_CHARS: usize = 80;
const MAX_CONTROL_LABEL_CHARS: usize = 120;
const MAX_CONTROL_TEXT_CHARS: usize = 256;
const TRUST_POLL_INTERVAL: usize = 16;

/// Scopes temporary script media state to one `(window_id, load_gen)`.
///
/// Seeking on the same media load keeps `(window_id, load_gen)` unchanged so
/// state survives seek; reopening or switching media advances `load_gen` and
/// starts clean; sibling windows have distinct `window_id` values and remain
/// completely isolated.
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

    /// Derive a media state key from a normal [`Scope`].
    /// Returns `None` outside normal profiles or when no media load is active.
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

type StateMap = BTreeMap<(String, MediaStateKey), BTreeMap<String, JsonValue>>;

/// Thread-safe, bounded per-`(plugin_id, window_id, load_gen)` temporary media state store.
#[derive(Clone, Default)]
pub struct MediaStateStore {
    inner: Arc<RwLock<StateMap>>,
}

impl MediaStateStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, plugin_id: &str, key: MediaStateKey, state_key: &str) -> Option<JsonValue> {
        let map = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        map.get(&(plugin_id.to_ascii_lowercase(), key))
            .and_then(|entries| entries.get(state_key))
            .cloned()
    }

    pub fn snapshot(&self, plugin_id: &str, key: MediaStateKey) -> BTreeMap<String, JsonValue> {
        let map = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        map.get(&(plugin_id.to_ascii_lowercase(), key))
            .cloned()
            .unwrap_or_default()
    }

    /// Drop all temporary state owned by a closed window across all plugins and loads.
    pub fn clear_window(&self, window_id: u64) {
        let mut map = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        map.retain(|(_, key), _| key.window_id != window_id);
    }

    /// Drop temporary state for one specific `(window_id, load_gen)`.
    pub fn clear_load(&self, window_id: u64, load_gen: u64) {
        let mut map = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        map.retain(|(_, key), _| !(key.window_id == window_id && key.load_gen == load_gen));
    }

    /// Advance a window to `new_load_gen`, clearing any stale older load state for
    /// that window while leaving sibling windows untouched.
    pub fn advance_load(&self, window_id: u64, new_load_gen: u64) {
        let mut map = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        map.retain(|(_, key), _| key.window_id != window_id || key.load_gen == new_load_gen);
    }

    /// Drop all temporary state for one plugin across all windows (disable/uninstall/revoke).
    pub fn clear_plugin(&self, plugin_id: &str) {
        let id = plugin_id.to_ascii_lowercase();
        let mut map = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        map.retain(|(owner, _), _| *owner != id);
    }

    /// Drop temporary state for one plugin in one window.
    pub fn clear_plugin_window(&self, plugin_id: &str, window_id: u64) {
        let id = plugin_id.to_ascii_lowercase();
        let mut map = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        map.retain(|(owner, key), _| !(*owner == id && key.window_id == window_id));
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
        let scope_key = (plugin_id.to_ascii_lowercase(), key);
        let mut map = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        if !map.contains_key(&scope_key) && map.len() >= MAX_STATE_SCOPES {
            return Err(ErrorCode::QuotaExceeded);
        }
        let mut merged = map.get(&scope_key).cloned().unwrap_or_default();
        for (k, v) in writes {
            validate_state_entry(&k, &v).map_err(|_| ErrorCode::QuotaExceeded)?;
            if !merged.contains_key(&k) && merged.len() >= MAX_STATE_KEYS {
                return Err(ErrorCode::QuotaExceeded);
            }
            merged.insert(k, v);
        }
        map.insert(scope_key, merged);
        Ok(())
    }
}

/// Map a host command identifier invoked via `commands.run(id)` to its required capability.
/// Unknown commands are rejected fail-closed with [`HostError::PermissionDenied`].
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

/// Host-owned set of approved capabilities exposed to one script invocation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionGrant {
    capabilities: BTreeSet<Capability>,
}

impl PermissionGrant {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Snapshot declared, currently user-granted capabilities from `session`.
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
        let mut capabilities = BTreeSet::new();
        for &cap in requested {
            if manifest.permissions.contains(&cap) && session.allows(owner, cap) {
                capabilities.insert(cap);
            }
        }
        Ok(Self { capabilities })
    }

    pub fn from_capabilities(caps: impl IntoIterator<Item = Capability>) -> Self {
        Self {
            capabilities: caps.into_iter().collect(),
        }
    }

    pub fn allows(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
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
///
/// Effects are staged during sandboxed execution and delivered ONLY after
/// `finish(...)` re-validates the session, grants, scope, and verified release.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptEffects {
    pub toasts: Vec<String>,
    pub commands: Vec<String>,
}

impl ScriptEffects {
    pub fn is_empty(&self) -> bool {
        self.toasts.is_empty() && self.commands.is_empty()
    }

    /// Convert emitted toasts into V2 [`HostCommand::ShowToast`] values.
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
                ScriptError::Syntax { .. }
                | ScriptError::InvalidControl { .. }
                | ScriptError::InvalidOutput { .. }
                | ScriptError::Runtime { .. }
                | ScriptError::Thrown { .. }
                | ScriptError::Host(HostError::InvalidArgument(_)) => ErrorCode::InvalidArgument,
                ScriptError::Host(HostError::Internal(_)) => ErrorCode::Internal,
            },
        }
    }

    pub fn is_permission_denied(&self) -> bool {
        matches!(
            self,
            Self::PermissionDenied(_)
                | Self::Host(ErrorCode::Denied)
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

    pub(crate) fn should_fault_instance(&self) -> bool {
        matches!(
            self,
            Self::Host(ErrorCode::Timeout | ErrorCode::Cancelled | ErrorCode::Internal)
                | Self::Script(
                    ScriptError::StepLimitExceeded { .. }
                        | ScriptError::CallDepthExceeded { .. }
                        | ScriptError::HeapLimitExceeded { .. }
                        | ScriptError::StringLimitExceeded { .. }
                        | ScriptError::CollectionLimitExceeded { .. }
                        | ScriptError::Timeout { .. }
                        | ScriptError::Cancelled
                        | ScriptError::Closed
                        | ScriptError::ForbiddenSyntax { .. }
                        | ScriptError::ForbiddenGlobal { .. }
                        | ScriptError::ForbiddenProperty { .. }
                )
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
///
/// Closing the window/panel, reloading/disabling the session, re-rendering,
/// uninstalling, or revoking trust invalidates this token immediately so late
/// callbacks are rejected with zero side effects.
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
    #[allow(clippy::too_many_arguments)]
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
                Scope::Normal {
                    window,
                    view,
                    media,
                    ..
                } if window == self.window_id && view == self.view_id && media == self.load_gen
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

/// Output of rendering a script `panel(ui, context)` export on a live lane.
#[derive(Clone, Debug)]
pub struct ScriptPanelRender {
    pub output: PanelOutput,
    pub effects: ScriptEffects,
    pub session_token: ScriptSessionToken,
}

/// Output of running a script `open(view)` viewer export on an authorized resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptViewerResult {
    pub output: ViewerOutput,
    pub effects: ScriptEffects,
}

type ReadFn = Box<dyn FnMut(u64, usize) -> Result<Vec<u8>, ReadError> + Send>;
type TrustCheck = Box<dyn Fn() -> Result<(), HostError> + Send>;

/// Bounded single-resource reader bound to one viewer invocation.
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
        let remaining_file = self.size.saturating_sub(self.offset);
        let want = (max_bytes.min(budget_left) as u64).min(remaining_file) as usize;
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
        match String::from_utf8(collected) {
            Ok(text) => Ok(text),
            Err(err) => {
                let valid = err.utf8_error().valid_up_to();
                let incomplete = err.utf8_error().error_len().is_none();
                if truncated && incomplete && valid > 0 {
                    let bytes = err.into_bytes();
                    String::from_utf8(bytes[..valid].to_vec())
                        .map_err(|_| HostError::InvalidArgument("invalid UTF-8 text".into()))
                } else {
                    Err(HostError::InvalidArgument(
                        "selected resource is not valid UTF-8 text".into(),
                    ))
                }
            }
        }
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
    toasts: Vec<String>,
    commands: Vec<String>,
    viewer: Option<ScriptViewerReader>,
    trust_check: Option<TrustCheck>,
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
            toasts: Vec::new(),
            commands: Vec::new(),
            viewer: None,
            trust_check: None,
            cancel_polls: AtomicUsize::new(0),
        }
    }

    pub(crate) fn with_viewer(mut self, viewer: ScriptViewerReader) -> Self {
        self.viewer = Some(viewer);
        self
    }

    pub(crate) fn with_trust_check(mut self, check: TrustCheck) -> Self {
        self.trust_check = Some(check);
        self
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
            .is_some_and(|viewer| viewer.matched_prefix || viewer.spec.prefix_len() == 0)
    }

    fn check_tokens_and_deadline(&self) -> Result<(), HostError> {
        if self.cancel.is_cancelled() || self.worker.is_cancelled() {
            return Err(HostError::Cancelled);
        }
        if self.deadline.is_expired() {
            return Err(HostError::Timeout);
        }
        Ok(())
    }

    fn check_live(&self) -> Result<(), HostError> {
        self.check_tokens_and_deadline()?;
        if let Some(check) = &self.trust_check {
            check()?;
        }
        Ok(())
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
}

impl HostBridge for ScriptHostBridge {
    fn run_command(&mut self, id: &str) -> Result<(), HostError> {
        self.check_live()?;
        self.grants.allows_command(id)?;
        self.check_command_budget()?;
        self.commands.push(id.to_owned());
        Ok(())
    }

    fn media_get(&mut self, key: &str) -> Result<Option<JsonValue>, HostError> {
        self.check_live()?;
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
        validate_state_key(key)?;
        Ok(self
            .staged_media
            .get(key)
            .or_else(|| self.initial_media.get(key))
            .cloned())
    }

    fn media_set(&mut self, key: &str, value: JsonValue) -> Result<(), HostError> {
        self.check_live()?;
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
        validate_state_entry(key, &value)?;
        let projected_keys = self.initial_media.len()
            + self
                .staged_media
                .keys()
                .filter(|k| !self.initial_media.contains_key(*k))
                .count()
            + usize::from(
                !self.initial_media.contains_key(key) && !self.staged_media.contains_key(key),
            );
        if projected_keys > MAX_STATE_KEYS {
            return Err(HostError::LimitExceeded(format!(
                "media_state exceeded key limit ({MAX_STATE_KEYS})"
            )));
        }
        self.staged_media.insert(key.to_owned(), value);
        Ok(())
    }

    fn toast(&mut self, text: &str) -> Result<(), HostError> {
        self.check_live()?;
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
        self.check_live()?;
        if !self.grants.allows_read_selected_resource() {
            return Err(HostError::PermissionDenied(
                "readText requires capability `read_selected_resource`".into(),
            ));
        }
        let cancel = self.cancel.clone();
        let worker = self.worker.clone();
        let deadline = self.deadline;
        let trust = self.trust_check.as_deref();
        let check = || -> Result<(), HostError> {
            if cancel.is_cancelled() || worker.is_cancelled() {
                return Err(HostError::Cancelled);
            }
            if deadline.is_expired() {
                return Err(HostError::Timeout);
            }
            if let Some(trust_fn) = trust {
                trust_fn()?;
            }
            Ok(())
        };
        let Some(viewer) = self.viewer.as_mut() else {
            return Err(HostError::PermissionDenied(
                "no authorized selected resource bound to this invocation".into(),
            ));
        };
        viewer.read_text(max_bytes, &check)
    }

    fn check_cancelled(&self) -> Result<(), HostError> {
        self.check_tokens_and_deadline()?;
        let poll = self.cancel_polls.fetch_add(1, Ordering::Relaxed) + 1;
        if poll.is_multiple_of(TRUST_POLL_INTERVAL)
            && let Some(check) = &self.trust_check
        {
            check()?;
        }
        Ok(())
    }
}

fn validate_state_key(key: &str) -> Result<(), HostError> {
    if key.is_empty() || key.len() > MAX_STATE_KEY_BYTES || has_control_or_bidi(key) {
        return Err(HostError::InvalidArgument("invalid media_state key".into()));
    }
    Ok(())
}

fn validate_state_entry(key: &str, value: &JsonValue) -> Result<(), HostError> {
    validate_state_key(key)?;
    bounded_json::encode(value, MAX_STATE_VALUE_BYTES)
        .map_err(|_| HostError::LimitExceeded("media_state value exceeded 16 KiB limit".into()))?;
    Ok(())
}

fn validate_controls(controls: &[ControlDescriptor]) -> Result<(), ScriptRuntimeError> {
    let mut ids = BTreeSet::new();
    for control in controls {
        let id = control.id.trim();
        if id.is_empty()
            || id.len() != control.id.len()
            || id.chars().count() > MAX_CONTROL_ID_CHARS
            || has_control_or_bidi(id)
            || !ids.insert(id)
        {
            return Err(ScriptError::InvalidControl {
                reason: format!("invalid or duplicate control id `{}`", control.id),
            }
            .into());
        }
        let label = control.label.trim();
        if label.is_empty()
            || label.chars().count() > MAX_CONTROL_LABEL_CHARS
            || has_control_or_bidi(label)
            || label.contains(['\r', '\n', '\u{2028}', '\u{2029}'])
        {
            return Err(ScriptError::InvalidControl {
                reason: format!("invalid accessible label on control `{id}`"),
            }
            .into());
        }
        if let Some(desc) = &control.description
            && (desc.chars().count() > MAX_CONTROL_TEXT_CHARS || has_control_or_bidi(desc))
        {
            return Err(ScriptError::InvalidControl {
                reason: format!("invalid description on control `{id}`"),
            }
            .into());
        }
        if let Some(val) = &control.value
            && (val.chars().count() > MAX_CONTROL_TEXT_CHARS || has_control_or_bidi(val))
        {
            return Err(ScriptError::InvalidControl {
                reason: format!("invalid value on control `{id}`"),
            }
            .into());
        }
    }
    Ok(())
}

fn validate_panel_output(output: &PanelOutput) -> Result<(), ScriptRuntimeError> {
    if let Some(title) = &output.title
        && (title.trim().is_empty()
            || title.chars().count() > MAX_CONTROL_LABEL_CHARS
            || has_control_or_bidi(title)
            || title.contains(['\r', '\n', '\u{2028}', '\u{2029}']))
    {
        return Err(ScriptError::InvalidOutput {
            reason: "invalid panel title".into(),
        }
        .into());
    }
    validate_controls(&output.controls)
}

fn validate_viewer_output(output: &ViewerOutput) -> Result<(), ScriptRuntimeError> {
    if let Some(title) = &output.title
        && (title.trim().is_empty()
            || title.chars().count() > MAX_CONTROL_LABEL_CHARS
            || has_control_or_bidi(title)
            || title.contains(['\r', '\n', '\u{2028}', '\u{2029}']))
    {
        return Err(ScriptError::InvalidOutput {
            reason: "invalid viewer title".into(),
        }
        .into());
    }
    validate_controls(&output.controls)
}

/// Extract verified UTF-8 `plugin.js` from an already-verified [`InstalledPackage`].
pub(crate) fn extract_script_source(
    package: &InstalledPackage,
    limits: &Limits,
) -> Result<String, ScriptRuntimeError> {
    if PackageEntry::from_manifest(package.manifest()) != Ok(PackageEntry::Script) {
        return Err(ErrorCode::Unsupported.into());
    }
    let mut archive = ZipArchive::new(Cursor::new(package.archive_bytes()))
        .map_err(|_| ErrorCode::InvalidArgument)?;
    let mut file = archive
        .by_name(SCRIPT_ENTRY)
        .map_err(|_| ErrorCode::InvalidArgument)?;
    let max_bytes = limits
        .max_source_bytes
        .min(Limits::default().max_source_bytes);
    if file.size() > max_bytes as u64 {
        return Err(ScriptError::SourceTooLarge {
            size: file.size() as usize,
            limit: max_bytes,
        }
        .into());
    }
    let mut bytes = vec![0; file.size() as usize];
    file.read_exact(&mut bytes)
        .map_err(|_| ErrorCode::InvalidArgument)?;
    if file
        .read(&mut [0])
        .map_err(|_| ErrorCode::InvalidArgument)?
        != 0
    {
        return Err(ErrorCode::InvalidArgument.into());
    }
    String::from_utf8(bytes).map_err(|_| ErrorCode::InvalidArgument.into())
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
    instance: ScriptInstance,
    render_generation: u64,
}

/// Serial per-lane executor owning at most one live [`ScriptInstance`].
///
/// Dropping or closing this executor unconditionally calls [`ScriptInstance::close`]
/// and marks the shared `closed_flag` so any late callbacks fail with zero side effects.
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
        if let Some(mut active) = self.active.take() {
            active.instance.close();
        }
    }

    fn build_bridge<T: ReleaseVerifier + Clone + Send + 'static>(
        ctx: &ScriptCallContext<'_>,
        store: InstallStore,
        selected: SelectedRelease,
        trust: T,
        viewer: Option<ScriptViewerReader>,
    ) -> ScriptHostBridge {
        let media_key = MediaStateKey::from_scope(ctx.scope);
        let expected_source = selected.source().clone();
        let expected_sha = selected.sha256();
        let trust_check: TrustCheck = Box::new(move || {
            let release = trust
                .verify(selected.id(), selected.version())
                .map_err(|_| {
                    HostError::PermissionDenied("plugin release untrusted or revoked".into())
                })?;
            if release.sha256 != expected_sha || release.source != expected_source {
                return Err(HostError::PermissionDenied(
                    "plugin release trust changed".into(),
                ));
            }
            let current = store
                .selected(selected.id())
                .map_err(|_| HostError::Cancelled)?
                .ok_or(HostError::Cancelled)?;
            if !current.same_selection(&selected) {
                return Err(HostError::Cancelled);
            }
            Ok(())
        });
        let mut bridge = ScriptHostBridge::new(
            ctx.grants.clone(),
            ctx.cancel.clone(),
            ctx.worker.clone(),
            ctx.deadline,
            ctx.limits.max_commands,
            media_key,
            ctx.initial_media.clone(),
        )
        .with_trust_check(trust_check);
        if let Some(viewer) = viewer {
            bridge = bridge.with_viewer(viewer);
        }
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
        let matches_cached = self.active.as_ref().is_some_and(|active| {
            !active.instance.is_closed()
                && active.worker.same_token(ctx.worker)
                && active.owner == *ctx.owner
                && active.scope == ctx.scope
                && active.source == *package.source()
                && active.digest == package.sha256()
        });
        if !matches_cached {
            if let Some(mut old) = self.active.take() {
                old.instance.close();
            }
            let source = extract_script_source(package, &ctx.limits)?;
            let effective_limits = effective_limits(ctx.limits, ctx.deadline);
            let module = CompiledModule::compile(&source, &effective_limits)?;
            let instance = ScriptInstance::new(&module, effective_limits, bridge)?;
            self.active = Some(ActiveScript {
                worker: ctx.worker.clone(),
                owner: ctx.owner.clone(),
                scope: ctx.scope,
                source: package.source().clone(),
                digest: package.sha256(),
                instance,
                render_generation: 0,
            });
        }
        self.active
            .as_mut()
            .ok_or_else(|| ErrorCode::Internal.into())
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
        let result = (|| -> Result<(), ScriptRuntimeError> {
            let active = self.prepare(package, ctx, &mut bridge)?;
            match entry {
                Some(EntryExport::Activate) => active.instance.activate(&mut bridge)?,
                Some(EntryExport::Run) => active.instance.run(&mut bridge)?,
                Some(EntryExport::Panel | EntryExport::Open) => {
                    return Err(ErrorCode::Unsupported.into());
                }
                None => {
                    if active.instance.has_entry(EntryExport::Run) {
                        active.instance.run(&mut bridge)?;
                    } else if active.instance.has_entry(EntryExport::Activate) {
                        active.instance.activate(&mut bridge)?;
                    } else {
                        return Err(ScriptError::MissingExport {
                            name: EntryExport::Run.as_str().to_owned(),
                        }
                        .into());
                    }
                }
            }
            Ok(())
        })();
        if let Err(err) = result {
            if err.should_fault_instance() {
                self.close();
            }
            return Err(err);
        }
        let (effects, media_writes) = bridge.into_parts();
        Ok(ScriptExecution {
            value: effects,
            plugin_id: package.manifest().id.clone(),
            media_key: MediaStateKey::from_scope(ctx.scope),
            media_writes,
        })
    }

    pub(crate) fn render_panel<T: ReleaseVerifier + Clone + Send + 'static>(
        &mut self,
        package: &InstalledPackage,
        store: InstallStore,
        trust: T,
        ctx: &ScriptCallContext<'_>,
    ) -> Result<ScriptExecution<ScriptPanelRender>, ScriptRuntimeError> {
        let mut bridge = Self::build_bridge(ctx, store, ctx.selected.clone(), trust, None);
        let rendered = (|| -> Result<(PanelOutput, u64), ScriptRuntimeError> {
            let active = self.prepare(package, ctx, &mut bridge)?;
            let output = active.instance.render_panel_output(&mut bridge)?;
            validate_panel_output(&output)?;
            active.render_generation = active.render_generation.saturating_add(1);
            Ok((output, active.render_generation))
        })();
        let (output, render_generation) = match rendered {
            Ok(pair) => pair,
            Err(err) => {
                if err.should_fault_instance() {
                    self.close();
                }
                return Err(err);
            }
        };
        let (effects, media_writes) = bridge.into_parts();
        let session_token = ScriptSessionToken::new(
            ctx.identity.clone(),
            ctx.scope,
            ctx.selected,
            render_generation,
            ctx.worker.clone(),
            self.closed_flag.clone(),
        )?;
        Ok(ScriptExecution {
            value: ScriptPanelRender {
                output,
                effects,
                session_token,
            },
            plugin_id: package.manifest().id.clone(),
            media_key: MediaStateKey::from_scope(ctx.scope),
            media_writes,
        })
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
        let Some(active) = self.active.as_mut() else {
            return Err(ScriptError::Closed.into());
        };
        if active.instance.is_closed()
            || !active.worker.same_token(ctx.worker)
            || active.owner != *ctx.owner
            || active.scope != ctx.scope
            || active.source != *package.source()
            || active.digest != package.sha256()
        {
            return Err(ScriptError::Closed.into());
        }
        if active.render_generation != token.render_generation() {
            return Err(ScriptError::UnknownCallback { id: callback_id }.into());
        }
        let mut bridge = Self::build_bridge(ctx, store, ctx.selected.clone(), trust, None);
        let result = active
            .instance
            .invoke_callback(callback_id, &mut bridge)
            .map_err(ScriptRuntimeError::from);
        if let Err(err) = result {
            if err.should_fault_instance() {
                self.close();
            }
            return Err(err);
        }
        let (effects, media_writes) = bridge.into_parts();
        Ok(ScriptExecution {
            value: effects,
            plugin_id: package.manifest().id.clone(),
            media_key: MediaStateKey::from_scope(ctx.scope),
            media_writes,
        })
    }

    pub(crate) fn open_viewer<T: ReleaseVerifier + Clone + Send + 'static>(
        &mut self,
        package: &InstalledPackage,
        store: InstallStore,
        trust: T,
        ctx: &ScriptCallContext<'_>,
        viewer: ScriptViewerReader,
    ) -> Result<ScriptExecution<ScriptViewerResult>, ScriptRuntimeError> {
        // Viewer invocations never share or retain state across private inputs.
        self.close_cached_only();
        if !supports_viewer(package.manifest()) {
            return Err(ErrorCode::Denied.into());
        }
        let mut bridge = Self::build_bridge(ctx, store, ctx.selected.clone(), trust, Some(viewer));
        let effective_limits = effective_limits(ctx.limits, ctx.deadline);
        let source = extract_script_source(package, &effective_limits)?;
        let module = CompiledModule::compile(&source, &effective_limits)?;
        let mut instance = ScriptInstance::new(&module, effective_limits, &mut bridge)?;
        let output = instance.open_viewer(&mut bridge);
        instance.close();
        let output = output?;
        if !bridge.viewer_matched_prefix() {
            return Err(ErrorCode::Unsupported.into());
        }
        validate_viewer_output(&output)?;
        let (effects, media_writes) = bridge.into_parts();
        Ok(ScriptExecution {
            value: ScriptViewerResult { output, effects },
            plugin_id: package.manifest().id.clone(),
            media_key: MediaStateKey::from_scope(ctx.scope),
            media_writes,
        })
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
    let remaining = deadline.instant().saturating_duration_since(Instant::now());
    limits.timeout = limits.timeout.min(remaining);
    limits
}
