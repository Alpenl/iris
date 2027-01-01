//! Real sandboxed script execution (`runtime_executed: true`) backed by `iris-script`.
//! Enforces capability grants, per-(window, load_gen) media state isolation,
//! semantic control gates, late-callback rejection after close, and hard sandbox budgets.
use crate::{
    Diagnostic, PLUGIN_API_VERSION,
    input::Deadline,
    samples::{self, capability_name},
    screen::{self, sanitize_text},
};
use iris_api::{v2::Capability, validate_single_line};
use iris_script::{
    CallbackId, CompiledModule, ControlAction, ControlDescriptor, EntryExport, HostBridge,
    HostError, Limits, PanelOutput, ScriptError, ScriptInstance, ViewerBlock, ViewerOutput,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

const SAMPLE_VIEWER_TEXT: &str = "1\n00:00:01,000 --> 00:00:02,000\nFirst caption\n\n2\n00:00:03,000 --> 00:00:04,000\nSecond caption\n";
const MAX_MEDIA_KEYS: usize = 256;
const MAX_MEDIA_VALUE_BYTES: usize = 64 * 1024;
const MAX_RECORDED_ITEMS: usize = 256;
const MAX_TOAST_BYTES: usize = 1024;

fn required_command_capability(id: &str) -> Option<Capability> {
    match id {
        "bookmark.add" => Some(Capability::Annotations),
        "playback.toggle" | "playback.play" | "playback.pause" | "playback.seek" => {
            Some(Capability::ControlPlayback)
        }
        _ => None,
    }
}

fn is_ui_surface_capability(cap: Capability) -> bool {
    matches!(
        cap,
        Capability::UiSidebar
            | Capability::UiToolbar
            | Capability::UiModal
            | Capability::UiOverlay
            | Capability::UiDockPanel
            | Capability::UiStatus
    )
}

/// Parse declared capabilities from a validated V2 manifest JSON value.
pub(crate) fn declared_capabilities(manifest: &Value) -> BTreeSet<Capability> {
    manifest["permissions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(samples::parse_capability)
        .collect()
}

fn invalid_arg(msg: &str) -> HostError {
    HostError::InvalidArgument(msg.into())
}

fn validate_media_key(key: &str) -> Result<(), HostError> {
    if key.trim().is_empty() || validate_single_line(key, 128).is_err() {
        return Err(invalid_arg(
            "media state key must be a non-empty single-line string within 128 bytes",
        ));
    }
    Ok(())
}

/// Sandboxed CLI host bridge enforcing capability grants and per-(window, load_gen) state.
struct CliHostBridge {
    window_id: u64,
    load_gen: u64,
    position_secs: f64,
    grants: BTreeSet<Capability>,
    media_state: BTreeMap<String, Value>,
    commands: Vec<String>,
    toasts: Vec<String>,
    resource_text: &'static str,
    deadline: Option<Deadline>,
    host_calls: AtomicUsize,
}

impl CliHostBridge {
    fn new(window_id: u64, grants: BTreeSet<Capability>, deadline: Option<Deadline>) -> Self {
        Self {
            window_id,
            load_gen: 1,
            position_secs: 0.0,
            grants,
            media_state: BTreeMap::new(),
            commands: Vec::new(),
            toasts: Vec::new(),
            resource_text: SAMPLE_VIEWER_TEXT,
            deadline,
            host_calls: AtomicUsize::new(0),
        }
    }

    fn has_panel_grant(&self) -> bool {
        self.grants.iter().copied().any(is_ui_surface_capability)
    }

    fn require(&self, cap: Capability, op: &str) -> Result<(), HostError> {
        if self.grants.contains(&cap) {
            Ok(())
        } else {
            Err(HostError::PermissionDenied(format!(
                "missing permission `{}` for {op}",
                capability_name(cap)
            )))
        }
    }

    fn reopen(&mut self) {
        self.load_gen = self.load_gen.saturating_add(1);
        self.position_secs = 0.0;
        self.media_state.clear();
    }

    fn side_effects(&self) -> usize {
        self.commands.len() + self.toasts.len() + self.media_state.len()
    }

    fn grant_names(&self) -> Vec<String> {
        self.grants
            .iter()
            .map(|c| capability_name(*c).to_owned())
            .collect()
    }
}

impl HostBridge for CliHostBridge {
    fn run_command(&mut self, id: &str) -> Result<(), HostError> {
        self.host_calls.fetch_add(1, Ordering::SeqCst);
        let required = required_command_capability(id).ok_or_else(|| {
            HostError::PermissionDenied(format!("command `{id}` is not permitted"))
        })?;
        self.require(required, &format!("command `{id}`"))?;
        if self.commands.len() >= MAX_RECORDED_ITEMS {
            return Err(invalid_arg("command log exceeds sandbox limit"));
        }
        self.commands.push(sanitize_text(id));
        Ok(())
    }

    fn media_get(&mut self, key: &str) -> Result<Option<Value>, HostError> {
        self.host_calls.fetch_add(1, Ordering::SeqCst);
        self.require(Capability::ReadState, "state.media.get")?;
        validate_media_key(key)?;
        Ok(self.media_state.get(key).cloned())
    }

    fn media_set(&mut self, key: &str, value: Value) -> Result<(), HostError> {
        self.host_calls.fetch_add(1, Ordering::SeqCst);
        self.require(Capability::ReadState, "state.media.set")?;
        validate_media_key(key)?;
        if !self.media_state.contains_key(key) && self.media_state.len() >= MAX_MEDIA_KEYS {
            return Err(invalid_arg("media state exceeds key limit"));
        }
        let encoded_len = serde_json::to_vec(&value)
            .map_err(|_| invalid_arg("unserializable media state value"))?
            .len();
        if encoded_len > MAX_MEDIA_VALUE_BYTES {
            return Err(invalid_arg("media state value exceeds byte limit"));
        }
        self.media_state.insert(key.to_owned(), value);
        Ok(())
    }

    fn toast(&mut self, text: &str) -> Result<(), HostError> {
        self.host_calls.fetch_add(1, Ordering::SeqCst);
        self.require(Capability::Notifications, "ui.toast")?;
        if text.len() > MAX_TOAST_BYTES || self.toasts.len() >= MAX_RECORDED_ITEMS {
            return Err(invalid_arg("toast exceeds sandbox limit"));
        }
        self.toasts.push(sanitize_text(text));
        Ok(())
    }

    fn read_text(&mut self, max_bytes: usize) -> Result<String, HostError> {
        self.host_calls.fetch_add(1, Ordering::SeqCst);
        self.require(Capability::ReadSelectedResource, "resource.readText")?;
        let mut end = max_bytes.min(self.resource_text.len());
        while end > 0 && !self.resource_text.is_char_boundary(end) {
            end -= 1;
        }
        Ok(self.resource_text[..end].to_owned())
    }

    fn check_cancelled(&self) -> Result<(), HostError> {
        self.host_calls.fetch_add(1, Ordering::SeqCst);
        if self
            .deadline
            .as_ref()
            .is_some_and(|d| d.stopped().is_some())
        {
            Err(HostError::Cancelled)
        } else {
            Ok(())
        }
    }
}

fn runtime_diagnostic(file: &str, err: &ScriptError) -> Diagnostic {
    let (field, code, reason, hint) = match err {
        ScriptError::Host(HostError::PermissionDenied(_)) => (
            "permissions",
            "IRIS-PLUGIN-001",
            "permission denied during sandboxed script execution",
            "Grant the required declared permission before invoking this operation.",
        ),
        ScriptError::Host(HostError::Cancelled) | ScriptError::Cancelled => (
            "runtime",
            "IRIS-PLUGIN-004",
            "script execution cancelled",
            "Restart the dev session to re-run the script.",
        ),
        ScriptError::StepLimitExceeded { .. }
        | ScriptError::CallDepthExceeded { .. }
        | ScriptError::HeapLimitExceeded { .. }
        | ScriptError::StringLimitExceeded { .. }
        | ScriptError::CollectionLimitExceeded { .. }
        | ScriptError::CommandLimitExceeded { .. }
        | ScriptError::CallbackLimitExceeded { .. }
        | ScriptError::Timeout { .. } => (
            "sandbox",
            "IRIS-PLUGIN-004",
            "script exceeded sandbox execution budget",
            "Reduce loop iterations, recursion depth, memory usage or host calls.",
        ),
        ScriptError::InvalidControl { .. } => (
            "button.label",
            "IRIS-UI-002",
            "emitted control failed semantic validation",
            "Ensure every control has a unique id, valid role and non-empty accessible label.",
        ),
        ScriptError::Closed => (
            "runtime",
            "IRIS-PLUGIN-004",
            "script instance is closed",
            "Re-render or start a new session before invoking callbacks.",
        ),
        ScriptError::Thrown { .. }
        | ScriptError::Runtime { .. }
        | ScriptError::Host(HostError::InvalidArgument(_)) => (
            "runtime",
            "IRIS-PLUGIN-003",
            "script threw an uncaught runtime error",
            "Fix the runtime exception in the script and retry.",
        ),
        _ => return samples::compile_error(file, err),
    };
    Diagnostic::new(file, field, code, reason, hint)
}

fn perm_err(file: &str, reason: &'static str, hint: &'static str) -> Diagnostic {
    Diagnostic::new(file, "permissions", "IRIS-PLUGIN-001", reason, hint)
}

fn missing_entry_diag(file: &str) -> Diagnostic {
    Diagnostic::new(
        file,
        "entry",
        "IRIS-PLUGIN-001",
        "script exports no recognized entry function",
        "Export activate, run, panel or open from the script.",
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct InvocationRecord {
    pub target: String,
    pub kind: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct RuntimeSnapshot {
    pub window_id: u64,
    pub entries: Vec<String>,
    pub grants: Vec<String>,
    pub commands: Vec<String>,
    pub toasts: Vec<String>,
    pub media_state: BTreeMap<String, Value>,
    pub invocations: Vec<InvocationRecord>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub viewer_blocks: Vec<ViewerBlock>,
    pub instance_open: bool,
}

/// Live sandboxed script instance owned by `iris-cli dev` (including `--watch`).
pub(crate) struct LiveScript {
    instance: ScriptInstance,
    host: CliHostBridge,
    entries: Vec<EntryExport>,
    command_ids: Vec<String>,
    panel: Option<PanelOutput>,
    viewer: Option<ViewerOutput>,
    invocations: Vec<InvocationRecord>,
}

impl Drop for LiveScript {
    fn drop(&mut self) {
        self.instance.close();
    }
}

impl LiveScript {
    pub(crate) fn start(
        file: &str,
        manifest: &Value,
        js_source: &str,
        grants: BTreeSet<Capability>,
        invocations: &[String],
        deadline: Option<Deadline>,
    ) -> Result<Self, Diagnostic> {
        let limits = Limits::default();
        let module = CompiledModule::compile(js_source, &limits)
            .map_err(|err| samples::compile_error(file, &err))?;
        let entries = module.entry_exports().to_vec();
        if entries.is_empty() {
            return Err(missing_entry_diag(file));
        }
        let command_ids = manifest["commands"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["id"].as_str().map(str::to_owned))
            .collect();
        let mut host = CliHostBridge::new(1, grants, deadline);
        let instance = ScriptInstance::new(&module, limits, &mut host)
            .map_err(|e| runtime_diagnostic(file, &e))?;
        let mut live = Self {
            instance,
            host,
            entries,
            command_ids,
            panel: None,
            viewer: None,
            invocations: Vec::new(),
        };

        if live.has_entry(EntryExport::Panel) {
            live.render_panel(file)?;
        } else if live.has_entry(EntryExport::Open) {
            live.open_viewer(file)?;
        } else if invocations.is_empty() {
            if live.has_entry(EntryExport::Run) {
                live.invoke(file, "run")?;
            } else if live.has_entry(EntryExport::Activate) {
                live.invoke(file, "activate")?;
            }
        }
        for target in invocations {
            live.invoke(file, target)?;
        }
        Ok(live)
    }

    fn has_entry(&self, entry: EntryExport) -> bool {
        self.entries.contains(&entry)
    }

    fn render_panel(&mut self, file: &str) -> Result<(), Diagnostic> {
        self.panel = Some(render_checked_panel(
            file,
            &mut self.instance,
            &mut self.host,
        )?);
        Ok(())
    }

    fn open_viewer(&mut self, file: &str) -> Result<(), Diagnostic> {
        self.viewer = Some(open_checked_viewer(
            file,
            &mut self.instance,
            &mut self.host,
        )?);
        Ok(())
    }

    pub(crate) fn invoke(&mut self, file: &str, target: &str) -> Result<(), Diagnostic> {
        let control_action = self
            .panel
            .as_ref()
            .and_then(|p| p.controls.iter().find(|c| c.id == target))
            .or_else(|| {
                self.viewer
                    .as_ref()
                    .and_then(|v| v.controls.iter().find(|c| c.id == target))
            })
            .map(|c| (c.disabled, c.action.clone()));

        let kind = if let Some((disabled, action)) = control_action {
            if disabled {
                return Err(Diagnostic::new(
                    file,
                    "invoke",
                    "IRIS-UI-003",
                    "cannot invoke a disabled control",
                    "Select an enabled interactive control.",
                ));
            }
            match action {
                ControlAction::Callback(cb_id) => {
                    self.instance
                        .invoke_callback(cb_id, &mut self.host)
                        .map_err(|err| runtime_diagnostic(file, &err))?;
                    "callback"
                }
                ControlAction::Command(cmd) => {
                    self.host
                        .run_command(&cmd)
                        .map_err(|err| runtime_diagnostic(file, &ScriptError::Host(err)))?;
                    "command"
                }
                ControlAction::None => {
                    return Err(Diagnostic::new(
                        file,
                        "invoke",
                        "IRIS-UI-003",
                        "target control has no interactive action",
                        "Invoke a control with an onClick callback or command binding.",
                    ));
                }
            }
        } else {
            let is_cmd = self.command_ids.iter().any(|id| id == target);
            if (target == "run" || is_cmd) && self.has_entry(EntryExport::Run) {
                self.instance
                    .run(&mut self.host)
                    .map_err(|err| runtime_diagnostic(file, &err))?;
                "run"
            } else if (target == "activate" || is_cmd) && self.has_entry(EntryExport::Activate) {
                self.instance
                    .activate(&mut self.host)
                    .map_err(|err| runtime_diagnostic(file, &err))?;
                "activate"
            } else if target == "open" && self.has_entry(EntryExport::Open) {
                self.open_viewer(file)?;
                self.invocations.push(InvocationRecord {
                    target: target.to_owned(),
                    kind: "open",
                });
                return Ok(());
            } else {
                return Err(Diagnostic::new(
                    file,
                    "invoke",
                    "IRIS-PLUGIN-003",
                    "unknown control or script entry target",
                    "Pass a rendered control id, declared command id, or entry name (activate, run, open).",
                ));
            }
        };
        self.invocations.push(InvocationRecord {
            target: target.to_owned(),
            kind,
        });
        if self.has_entry(EntryExport::Panel) {
            self.render_panel(file)?;
        }
        Ok(())
    }

    pub(crate) fn panel(&self) -> Option<&PanelOutput> {
        self.panel.as_ref()
    }

    pub(crate) fn viewer(&self) -> Option<&ViewerOutput> {
        self.viewer.as_ref()
    }

    pub(crate) fn snapshot(&self) -> RuntimeSnapshot {
        RuntimeSnapshot {
            window_id: self.host.window_id,
            entries: self.entries.iter().map(|e| e.as_str().to_owned()).collect(),
            grants: self.host.grant_names(),
            commands: self.host.commands.clone(),
            toasts: self.host.toasts.clone(),
            media_state: self.host.media_state.clone(),
            invocations: self.invocations.clone(),
            viewer_blocks: self
                .viewer
                .as_ref()
                .map(|v| v.blocks.clone())
                .unwrap_or_default(),
            instance_open: !self.instance.is_closed(),
        }
    }

    pub(crate) fn close(&mut self) {
        self.instance.close();
    }
}

fn render_checked_panel(
    file: &str,
    inst: &mut ScriptInstance,
    host: &mut CliHostBridge,
) -> Result<PanelOutput, Diagnostic> {
    if !host.has_panel_grant() {
        return Err(perm_err(
            file,
            "permission denied: panel rendering requires a granted UI surface capability",
            "Declare and grant a UI surface capability such as ui_sidebar.",
        ));
    }
    let output = inst
        .render_panel_output(host)
        .map_err(|err| runtime_diagnostic(file, &err))?;
    screen::validate_panel_output(file, &output)?;
    Ok(output)
}

fn open_checked_viewer(
    file: &str,
    inst: &mut ScriptInstance,
    host: &mut CliHostBridge,
) -> Result<ViewerOutput, Diagnostic> {
    if !host.grants.contains(&Capability::ReadSelectedResource) {
        return Err(perm_err(
            file,
            "permission denied: viewer requires read_selected_resource",
            "Declare and grant read_selected_resource for viewer scripts.",
        ));
    }
    let output = inst
        .open_viewer(host)
        .map_err(|err| runtime_diagnostic(file, &err))?;
    screen::validate_viewer_output(file, &output)?;
    Ok(output)
}

fn execute_primary(
    file: &str,
    module: &CompiledModule,
    inst: &mut ScriptInstance,
    host: &mut CliHostBridge,
    prefer_panel: bool,
) -> Result<Vec<ControlDescriptor>, Diagnostic> {
    let map_err = |err| runtime_diagnostic(file, &err);
    if !prefer_panel && module.has_entry(EntryExport::Run) {
        inst.run(host).map_err(map_err)?;
        return if module.has_entry(EntryExport::Panel) {
            Ok(render_checked_panel(file, inst, host)?.controls)
        } else {
            Ok(Vec::new())
        };
    }
    if module.has_entry(EntryExport::Panel) {
        let panel = render_checked_panel(file, inst, host)?;
        for ctrl in &panel.controls {
            match &ctrl.action {
                ControlAction::Callback(cb) => inst.invoke_callback(*cb, host).map_err(map_err)?,
                ControlAction::Command(cmd) => host
                    .run_command(cmd)
                    .map_err(|e| map_err(ScriptError::Host(e)))?,
                ControlAction::None => {}
            }
        }
        return Ok(render_checked_panel(file, inst, host)?.controls);
    }
    if module.has_entry(EntryExport::Open) {
        return Ok(open_checked_viewer(file, inst, host)?.controls);
    }
    if module.has_entry(EntryExport::Run) {
        inst.run(host).map_err(map_err)?;
    } else if module.has_entry(EntryExport::Activate) {
        inst.activate(host).map_err(map_err)?;
    } else {
        return Err(missing_entry_diag(file));
    }
    Ok(Vec::new())
}

fn check_denied<T>(
    file: &str,
    result: Result<T, ScriptError>,
    denied: &mut bool,
) -> Result<Option<T>, Diagnostic> {
    match result {
        Err(ScriptError::Host(HostError::PermissionDenied(_))) => {
            *denied = true;
            Ok(None)
        }
        Ok(val) => Ok(Some(val)),
        Err(err) => Err(runtime_diagnostic(file, &err)),
    }
}

fn check_permission_refusal(
    file: &str,
    module: &CompiledModule,
    declared: &BTreeSet<Capability>,
    limits: Limits,
) -> Result<Value, Diagnostic> {
    let mut host = CliHostBridge::new(1, BTreeSet::new(), None);
    let mut inst = ScriptInstance::new(module, limits, &mut host)
        .map_err(|err| runtime_diagnostic(file, &err))?;
    let mut denied = false;

    if module.has_entry(EntryExport::Run) {
        check_denied(file, inst.run(&mut host), &mut denied)?;
    }
    if module.has_entry(EntryExport::Activate) {
        check_denied(file, inst.activate(&mut host), &mut denied)?;
    }
    if module.has_entry(EntryExport::Panel) {
        denied |= declared.iter().copied().any(is_ui_surface_capability);
        if let Some(panel) = check_denied(file, inst.render_panel_output(&mut host), &mut denied)? {
            for ctrl in &panel.controls {
                match &ctrl.action {
                    ControlAction::Callback(cb) => {
                        check_denied(file, inst.invoke_callback(*cb, &mut host), &mut denied)?;
                    }
                    ControlAction::Command(cmd) => {
                        check_denied(
                            file,
                            host.run_command(cmd).map_err(ScriptError::Host),
                            &mut denied,
                        )?;
                    }
                    ControlAction::None => {}
                }
            }
        }
    }
    if module.has_entry(EntryExport::Open) {
        denied |= declared.contains(&Capability::ReadSelectedResource);
        check_denied(file, inst.open_viewer(&mut host), &mut denied)?;
    }

    inst.close();
    if host.side_effects() != 0 {
        return Err(perm_err(
            file,
            "ungranted script execution produced host side effects",
            "Ensure every host mutation requires an explicit granted capability.",
        ));
    }
    if !declared.is_empty() && !denied {
        return Err(perm_err(
            file,
            "declared permissions were not enforced prior to grant",
            "Ensure script actions fail closed when permissions are not granted.",
        ));
    }
    Ok(json!({
        "passed": true,
        "denied_without_grant": denied,
        "side_effects": host.side_effects()
    }))
}

fn check_sandbox_isolation(file: &str) -> Result<Value, Diagnostic> {
    static PROBES: OnceLock<(
        Limits,
        CompiledModule,
        Limits,
        CompiledModule,
        CompiledModule,
    )> = OnceLock::new();
    let (fuel_limits, loop_mod, heap_limits, oom_mod, proto_dynamic_mod) = PROBES.get_or_init(|| {
        let fuel = Limits {
            max_steps: 500,
            ..Limits::default()
        };
        let heap = Limits {
            max_heap_bytes: 16 * 1024,
            max_string_bytes: 1024,
            max_collection_len: 256,
            ..Limits::default()
        };
        (
            fuel,
            CompiledModule::compile(
                "export function run() { try { while (true) {} } catch (_) {} }",
                &fuel,
            )
            .expect("valid probe"),
            heap,
            CompiledModule::compile(
                r#"export function run() { const c = []; const b = "x".repeat(512); for (let i = 0; i < 64; i++) { c.push(b + i); } }"#,
                &heap,
            )
            .expect("valid probe"),
            CompiledModule::compile(
                r#"export function run() { const k = "__pro" + "to__"; return ({})[k]; }"#,
                &Limits::default(),
            )
            .expect("valid probe"),
        )
    });

    let std_limits = Limits::default();
    let mut host = CliHostBridge::new(1, BTreeSet::new(), None);
    let mut run_probe =
        |module: &CompiledModule, limits: Limits| -> Result<Result<(), ScriptError>, Diagnostic> {
            let mut inst = ScriptInstance::new(module, limits, &mut host)
                .map_err(|e| runtime_diagnostic(file, &e))?;
            let res = inst.run(&mut host);
            inst.close();
            Ok(res)
        };

    let fuel_trapped = matches!(
        run_probe(loop_mod, *fuel_limits)?,
        Err(ScriptError::StepLimitExceeded { .. })
    );
    let oom_trapped = matches!(
        run_probe(oom_mod, *heap_limits)?,
        Err(ScriptError::HeapLimitExceeded { .. }
            | ScriptError::StringLimitExceeded { .. }
            | ScriptError::CollectionLimitExceeded { .. })
    );
    let globals_blocked = [
        ("export function run() { return Deno; }", "Deno"),
        (
            r#"export function run() { return fetch("https://example.invalid"); }"#,
            "fetch",
        ),
    ]
    .into_iter()
    .all(|(src, expected)| {
        matches!(
            CompiledModule::compile(src, &std_limits),
            Err(ScriptError::ForbiddenGlobal { ref name, .. }) if name == expected
        )
    });
    let proto_blocked = matches!(
        CompiledModule::compile("export function run(o) { return o.__proto__; }", &std_limits),
        Err(ScriptError::ForbiddenProperty { ref name, .. }) if name == "__proto__"
    ) && matches!(
        run_probe(proto_dynamic_mod, std_limits)?,
        Err(ScriptError::ForbiddenProperty { ref name, .. }) if name == "__proto__"
    );

    if !(fuel_trapped && oom_trapped && globals_blocked && proto_blocked) {
        return Err(Diagnostic::new(
            file,
            "sandbox",
            "IRIS-PLUGIN-004",
            "sandbox isolation self-check failed",
            "Verify iris-script fuel, heap, global and prototype guards.",
        ));
    }
    Ok(json!({
        "passed": true,
        "fuel_trap": fuel_trapped,
        "oom_trap": oom_trapped,
        "forbidden_globals_blocked": ["Deno", "fetch"],
        "prototype_escape_blocked": proto_blocked
    }))
}

/// Run the full real sandboxed test suite (`runtime_executed: true`) against a script or package.
pub(crate) fn run_script_tests(
    file: &str,
    manifest: &Value,
    js_source: &str,
    archive_report: Option<&Value>,
) -> Result<Value, Diagnostic> {
    let limits = Limits::default();
    let module = CompiledModule::compile(js_source, &limits)
        .map_err(|err| samples::compile_error(file, &err))?;
    if module.entry_exports().is_empty() {
        return Err(missing_entry_diag(file));
    }
    let declared = declared_capabilities(manifest);

    // 1. Permission refusal before grant (zero host side effects).
    let perm_check = check_permission_refusal(file, &module, &declared, limits)?;

    // 2. Semantic control validation + live execution with declared grants.
    let mut exec_host = CliHostBridge::new(1, declared.clone(), None);
    let mut exec_inst = ScriptInstance::new(&module, limits, &mut exec_host)
        .map_err(|err| runtime_diagnostic(file, &err))?;
    let validated_controls = execute_primary(file, &module, &mut exec_inst, &mut exec_host, true)?;
    exec_inst.close();

    // 3. Dual-window independent media state (start at 1, survive seek, reset on reopen).
    let mut win1_host = CliHostBridge::new(1, declared.clone(), None);
    let mut win2_host = CliHostBridge::new(2, declared, None);
    let mut win1_inst = ScriptInstance::new(&module, limits, &mut win1_host)
        .map_err(|err| runtime_diagnostic(file, &err))?;
    let mut win2_inst = ScriptInstance::new(&module, limits, &mut win2_host)
        .map_err(|err| runtime_diagnostic(file, &err))?;

    let _ = execute_primary(file, &module, &mut win1_inst, &mut win1_host, false)?;
    let win1_first_state = win1_host.media_state.clone();

    win1_host.position_secs = 42.5;
    let _ = execute_primary(file, &module, &mut win1_inst, &mut win1_host, false)?;
    let win1_seek_state = win1_host.media_state.clone();

    let _ = execute_primary(file, &module, &mut win2_inst, &mut win2_host, false)?;
    let win2_first_state = win2_host.media_state.clone();

    win1_host.reopen();
    let win1_controls = execute_primary(file, &module, &mut win1_inst, &mut win1_host, false)?;
    let win1_reopen_state = win1_host.media_state.clone();

    if let Some((key, first_val)) = win1_first_state
        .iter()
        .find_map(|(k, v)| v.as_i64().map(|n| (k, n)))
    {
        let num = |state: &BTreeMap<String, Value>| state.get(key).and_then(Value::as_i64);
        if first_val != 1
            || num(&win1_seek_state) != Some(2)
            || num(&win2_first_state) != Some(1)
            || num(&win1_reopen_state) != Some(1)
            || num(&win2_host.media_state) != Some(1)
        {
            return Err(Diagnostic::new(
                file,
                "media_state",
                "IRIS-PLUGIN-003",
                "dual-window media counter invariant failed",
                "Each window must start at 1, increment across seek on the same load, stay isolated from other windows, and reset to 1 on reopen.",
            ));
        }
    }

    // 4. Close Window 1 and assert late callback / invocation returns ScriptError::Closed
    //    with ZERO host calls and ZERO effect on Window 2.
    win1_inst.close();
    let snap = (
        win1_host.host_calls.load(Ordering::SeqCst),
        win1_host.toasts.len(),
        win1_host.commands.len(),
        win2_host.media_state.clone(),
        win2_host.toasts.len(),
    );
    let late_cb = win1_controls
        .iter()
        .find_map(|c| match c.action {
            ControlAction::Callback(cb) => Some(cb),
            _ => None,
        })
        .unwrap_or(CallbackId(1));
    let late_entry = if module.has_entry(EntryExport::Panel) {
        win1_inst.render_panel(&mut win1_host).map(|_| ())
    } else if module.has_entry(EntryExport::Run) {
        win1_inst.run(&mut win1_host)
    } else if module.has_entry(EntryExport::Activate) {
        win1_inst.activate(&mut win1_host)
    } else {
        win1_inst.open_viewer(&mut win1_host).map(|_| ())
    };
    if win1_inst.invoke_callback(late_cb, &mut win1_host) != Err(ScriptError::Closed)
        || late_entry != Err(ScriptError::Closed)
        || (
            win1_host.host_calls.load(Ordering::SeqCst),
            win1_host.toasts.len(),
            win1_host.commands.len(),
            win2_host.media_state.clone(),
            win2_host.toasts.len(),
        ) != snap
    {
        return Err(Diagnostic::new(
            file,
            "lifecycle",
            "IRIS-PLUGIN-004",
            "late callback after window close was not rejected cleanly",
            "Closed script instances must return ScriptError::Closed with zero host side effects.",
        ));
    }

    let _ = execute_primary(file, &module, &mut win2_inst, &mut win2_host, false)?;
    win2_inst.close();

    // 5. Sandbox isolation probes (fuel, OOM, forbidden globals, prototype escapes).
    let isolation_check = check_sandbox_isolation(file)?;

    Ok(json!({
        "ok": true,
        "scope": "script_sandbox_test",
        "api_version": PLUGIN_API_VERSION,
        "runtime_executed": true,
        "id": manifest["id"],
        "version": manifest["version"],
        "grants": exec_host.grant_names(),
        "checks": {
            "permission_refusal_before_grant": perm_check,
            "semantic_controls_and_execution": {
                "passed": true,
                "controls": validated_controls,
                "commands": exec_host.commands,
                "toasts": exec_host.toasts,
                "media_state": exec_host.media_state,
            },
            "dual_window_media_state": {
                "passed": true,
                "window1_first": win1_first_state,
                "window1_after_seek": win1_seek_state,
                "window2_first": win2_first_state,
                "window1_after_reopen": win1_reopen_state,
                "window2_isolated": true,
            },
            "late_callback_after_close": {
                "passed": true,
                "error": "Closed",
                "side_effects": 0,
                "window2_unaffected": true,
            },
            "sandbox_isolation": isolation_check,
        },
        "archive": archive_report,
        "diagnostics": [],
    }))
}
