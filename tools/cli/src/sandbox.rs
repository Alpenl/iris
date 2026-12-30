//! Real sandboxed script execution (`runtime_executed: true`) backed by `iris-script`.
//! Enforces capability grants, per-(window, load_gen) media state isolation,
//! semantic control gates, late-callback rejection after close, and hard sandbox budgets.
use crate::{
    Diagnostic, PLUGIN_API_VERSION,
    input::Deadline,
    samples::{self, capability_name},
    screen,
};
use iris_api::v2::Capability;
use iris_script::{
    CallbackId, CompiledModule, ControlAction, EntryExport, HostBridge, HostError, Limits,
    PanelOutput, ScriptError, ScriptInstance, ViewerBlock, ViewerOutput,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicUsize, Ordering},
};

const SAMPLE_VIEWER_TEXT: &str = "1\n00:00:01,000 --> 00:00:02,000\nFirst caption\n\n2\n00:00:03,000 --> 00:00:04,000\nSecond caption\n";

fn sanitize_text(value: &str) -> String {
    value
        .chars()
        .filter(|&c| !c.is_control() && !iris_api::is_bidi_control(c))
        .collect()
}

/// Exact command -> capability mapping matching `iris-plugin-host`.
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

/// Sandboxed CLI host bridge enforcing capability grants and per-(window, load_gen) state.
pub(crate) struct CliHostBridge {
    pub window_id: u64,
    pub load_gen: u64,
    pub position_secs: f64,
    grants: BTreeSet<Capability>,
    media_state: BTreeMap<String, Value>,
    commands: Vec<String>,
    toasts: Vec<String>,
    resource_text: String,
    deadline: Option<Deadline>,
    host_calls: AtomicUsize,
}

impl CliHostBridge {
    pub(crate) fn new(
        window_id: u64,
        grants: BTreeSet<Capability>,
        deadline: Option<Deadline>,
    ) -> Self {
        Self {
            window_id,
            load_gen: 1,
            position_secs: 0.0,
            grants,
            media_state: BTreeMap::new(),
            commands: Vec::new(),
            toasts: Vec::new(),
            resource_text: SAMPLE_VIEWER_TEXT.to_owned(),
            deadline,
            host_calls: AtomicUsize::new(0),
        }
    }

    pub(crate) fn has_panel_grant(&self) -> bool {
        self.grants.iter().copied().any(is_ui_surface_capability)
    }

    pub(crate) fn has_grant(&self, cap: Capability) -> bool {
        self.grants.contains(&cap)
    }

    /// Seeking on the same media load preserves per-load media state.
    pub(crate) fn seek(&mut self, seconds: f64) {
        self.position_secs = seconds;
    }

    /// Reopening media starts a fresh load generation and resets per-load media state.
    pub(crate) fn reopen(&mut self) {
        self.load_gen = self.load_gen.saturating_add(1);
        self.position_secs = 0.0;
        self.media_state.clear();
    }

    pub(crate) fn host_calls(&self) -> usize {
        self.host_calls.load(Ordering::SeqCst)
    }

    pub(crate) fn side_effect_count(&self) -> usize {
        self.commands.len() + self.toasts.len() + self.media_state.len()
    }

    pub(crate) fn media_state(&self) -> &BTreeMap<String, Value> {
        &self.media_state
    }

    pub(crate) fn commands(&self) -> &[String] {
        &self.commands
    }

    pub(crate) fn toasts(&self) -> &[String] {
        &self.toasts
    }

    pub(crate) fn grant_names(&self) -> Vec<String> {
        self.grants
            .iter()
            .map(|c| capability_name(*c).to_owned())
            .collect()
    }
}

impl HostBridge for CliHostBridge {
    fn run_command(&mut self, id: &str) -> Result<(), HostError> {
        self.host_calls.fetch_add(1, Ordering::SeqCst);
        let Some(required) = required_command_capability(id) else {
            return Err(HostError::PermissionDenied(format!(
                "command `{id}` is not permitted"
            )));
        };
        if !self.grants.contains(&required) {
            return Err(HostError::PermissionDenied(format!(
                "missing permission `{}` for command `{id}`",
                capability_name(required)
            )));
        }
        self.commands.push(sanitize_text(id));
        Ok(())
    }

    fn media_get(&mut self, key: &str) -> Result<Option<Value>, HostError> {
        self.host_calls.fetch_add(1, Ordering::SeqCst);
        if !self.grants.contains(&Capability::ReadState) {
            return Err(HostError::PermissionDenied(
                "missing permission `read_state` for state.media.get".into(),
            ));
        }
        Ok(self.media_state.get(key).cloned())
    }

    fn media_set(&mut self, key: &str, value: Value) -> Result<(), HostError> {
        self.host_calls.fetch_add(1, Ordering::SeqCst);
        if !self.grants.contains(&Capability::ReadState) {
            return Err(HostError::PermissionDenied(
                "missing permission `read_state` for state.media.set".into(),
            ));
        }
        self.media_state.insert(sanitize_text(key), value);
        Ok(())
    }

    fn toast(&mut self, text: &str) -> Result<(), HostError> {
        self.host_calls.fetch_add(1, Ordering::SeqCst);
        if !self.grants.contains(&Capability::Notifications) {
            return Err(HostError::PermissionDenied(
                "missing permission `notifications` for ui.toast".into(),
            ));
        }
        self.toasts.push(sanitize_text(text));
        Ok(())
    }

    fn read_text(&mut self, max_bytes: usize) -> Result<String, HostError> {
        self.host_calls.fetch_add(1, Ordering::SeqCst);
        if !self.grants.contains(&Capability::ReadSelectedResource) {
            return Err(HostError::PermissionDenied(
                "missing permission `read_selected_resource` for resource.readText".into(),
            ));
        }
        if self.resource_text.len() <= max_bytes {
            Ok(self.resource_text.clone())
        } else {
            let mut end = max_bytes;
            while end > 0 && !self.resource_text.is_char_boundary(end) {
                end -= 1;
            }
            Ok(self.resource_text[..end].to_owned())
        }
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

pub(crate) fn runtime_diagnostic(file: &str, err: &ScriptError) -> Diagnostic {
    match err {
        ScriptError::Host(HostError::PermissionDenied(_)) => Diagnostic::new(
            file,
            "permissions",
            "IRIS-PLUGIN-001",
            "permission denied during sandboxed script execution",
            "Grant the required declared permission before invoking this operation.",
        ),
        ScriptError::Host(HostError::Cancelled) | ScriptError::Cancelled => Diagnostic::new(
            file,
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
        | ScriptError::Timeout { .. } => Diagnostic::new(
            file,
            "sandbox",
            "IRIS-PLUGIN-004",
            "script exceeded sandbox execution budget",
            "Reduce loop iterations, recursion depth, memory usage or host calls.",
        ),
        ScriptError::InvalidControl { .. } => Diagnostic::new(
            file,
            "button.label",
            "IRIS-UI-002",
            "emitted control failed semantic validation",
            "Ensure every control has a unique id, valid role and non-empty accessible label.",
        ),
        ScriptError::Closed => Diagnostic::new(
            file,
            "runtime",
            "IRIS-PLUGIN-004",
            "script instance is closed",
            "Re-render or start a new session before invoking callbacks.",
        ),
        ScriptError::Thrown { .. } | ScriptError::Runtime { .. } => Diagnostic::new(
            file,
            "runtime",
            "IRIS-PLUGIN-003",
            "script threw an uncaught runtime error",
            "Fix the runtime exception in the script and retry.",
        ),
        _ => samples::compile_error(file, err),
    }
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
            return Err(Diagnostic::new(
                file,
                "entry",
                "IRIS-PLUGIN-001",
                "script exports no recognized entry function",
                "Export activate, run, panel or open from the script.",
            ));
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
        if !self.host.has_panel_grant() {
            return Err(Diagnostic::new(
                file,
                "permissions",
                "IRIS-PLUGIN-001",
                "permission denied: panel rendering requires a granted UI surface capability",
                "Declare and grant a UI surface capability such as ui_sidebar.",
            ));
        }
        let output = self
            .instance
            .render_panel_output(&mut self.host)
            .map_err(|err| runtime_diagnostic(file, &err))?;
        screen::validate_control_set(file, &output.controls)?;
        self.panel = Some(output);
        Ok(())
    }

    fn open_viewer(&mut self, file: &str) -> Result<(), Diagnostic> {
        if !self.host.has_grant(Capability::ReadSelectedResource) {
            return Err(Diagnostic::new(
                file,
                "permissions",
                "IRIS-PLUGIN-001",
                "permission denied: viewer requires read_selected_resource",
                "Declare and grant read_selected_resource for viewer scripts.",
            ));
        }
        let output = self
            .instance
            .open_viewer(&mut self.host)
            .map_err(|err| runtime_diagnostic(file, &err))?;
        screen::validate_control_set(file, &output.controls)?;
        self.viewer = Some(output);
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

        if let Some((disabled, action)) = control_action {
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
                    self.invocations.push(InvocationRecord {
                        target: target.to_owned(),
                        kind: "callback",
                    });
                }
                ControlAction::Command(cmd) => {
                    self.host
                        .run_command(&cmd)
                        .map_err(|err| runtime_diagnostic(file, &ScriptError::Host(err)))?;
                    self.invocations.push(InvocationRecord {
                        target: target.to_owned(),
                        kind: "command",
                    });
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
            if self.has_entry(EntryExport::Panel) {
                self.render_panel(file)?;
            }
            return Ok(());
        }

        let is_declared_command = self.command_ids.iter().any(|id| id == target);
        if (target == "run" || is_declared_command) && self.has_entry(EntryExport::Run) {
            self.instance
                .run(&mut self.host)
                .map_err(|err| runtime_diagnostic(file, &err))?;
            self.invocations.push(InvocationRecord {
                target: target.to_owned(),
                kind: "run",
            });
            if self.has_entry(EntryExport::Panel) {
                self.render_panel(file)?;
            }
            return Ok(());
        }
        if (target == "activate" || is_declared_command) && self.has_entry(EntryExport::Activate) {
            self.instance
                .activate(&mut self.host)
                .map_err(|err| runtime_diagnostic(file, &err))?;
            self.invocations.push(InvocationRecord {
                target: target.to_owned(),
                kind: "activate",
            });
            if self.has_entry(EntryExport::Panel) {
                self.render_panel(file)?;
            }
            return Ok(());
        }
        if target == "open" && self.has_entry(EntryExport::Open) {
            self.open_viewer(file)?;
            self.invocations.push(InvocationRecord {
                target: target.to_owned(),
                kind: "open",
            });
            return Ok(());
        }

        Err(Diagnostic::new(
            file,
            "invoke",
            "IRIS-PLUGIN-003",
            "unknown control or script entry target",
            "Pass a rendered control id, declared command id, or entry name (activate, run, open).",
        ))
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
            commands: self.host.commands().to_vec(),
            toasts: self.host.toasts().to_vec(),
            media_state: self.host.media_state().clone(),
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

/// Drive one primary interactive or command step on an instance and return the captured controls.
fn drive_primary_step(
    file: &str,
    module: &CompiledModule,
    inst: &mut ScriptInstance,
    host: &mut CliHostBridge,
) -> Result<Vec<CallbackId>, Diagnostic> {
    let mut callbacks = Vec::new();
    if module.has_entry(EntryExport::Run) {
        inst.run(host)
            .map_err(|err| runtime_diagnostic(file, &err))?;
        if module.has_entry(EntryExport::Panel) {
            let panel = inst
                .render_panel_output(host)
                .map_err(|err| runtime_diagnostic(file, &err))?;
            screen::validate_control_set(file, &panel.controls)?;
            for ctrl in &panel.controls {
                if let ControlAction::Callback(cb) = ctrl.action {
                    callbacks.push(cb);
                }
            }
        }
        return Ok(callbacks);
    }
    if module.has_entry(EntryExport::Panel) {
        let panel = inst
            .render_panel_output(host)
            .map_err(|err| runtime_diagnostic(file, &err))?;
        screen::validate_control_set(file, &panel.controls)?;
        for ctrl in &panel.controls {
            match &ctrl.action {
                ControlAction::Callback(cb) => {
                    callbacks.push(*cb);
                    inst.invoke_callback(*cb, host)
                        .map_err(|err| runtime_diagnostic(file, &err))?;
                }
                ControlAction::Command(cmd) => {
                    host.run_command(cmd)
                        .map_err(|err| runtime_diagnostic(file, &ScriptError::Host(err)))?;
                }
                ControlAction::None => {}
            }
        }
        let refreshed = inst
            .render_panel_output(host)
            .map_err(|err| runtime_diagnostic(file, &err))?;
        screen::validate_control_set(file, &refreshed.controls)?;
        callbacks.clear();
        for ctrl in &refreshed.controls {
            if let ControlAction::Callback(cb) = ctrl.action {
                callbacks.push(cb);
            }
        }
        return Ok(callbacks);
    }
    if module.has_entry(EntryExport::Activate) {
        inst.activate(host)
            .map_err(|err| runtime_diagnostic(file, &err))?;
        return Ok(callbacks);
    }
    if module.has_entry(EntryExport::Open) {
        let output = inst
            .open_viewer(host)
            .map_err(|err| runtime_diagnostic(file, &err))?;
        screen::validate_control_set(file, &output.controls)?;
        for ctrl in &output.controls {
            if let ControlAction::Callback(cb) = ctrl.action {
                callbacks.push(cb);
            }
        }
        return Ok(callbacks);
    }
    Err(Diagnostic::new(
        file,
        "entry",
        "IRIS-PLUGIN-001",
        "script exports no recognized entry function",
        "Export activate, run, panel or open from the script.",
    ))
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
        match inst.run(&mut host) {
            Err(ScriptError::Host(HostError::PermissionDenied(_))) => denied = true,
            Ok(()) => {}
            Err(err) => return Err(runtime_diagnostic(file, &err)),
        }
    }
    if module.has_entry(EntryExport::Activate) {
        match inst.activate(&mut host) {
            Err(ScriptError::Host(HostError::PermissionDenied(_))) => denied = true,
            Ok(()) => {}
            Err(err) => return Err(runtime_diagnostic(file, &err)),
        }
    }
    if module.has_entry(EntryExport::Panel) {
        if !host.has_panel_grant() && declared.iter().copied().any(is_ui_surface_capability) {
            denied = true;
        }
        match inst.render_panel_output(&mut host) {
            Err(ScriptError::Host(HostError::PermissionDenied(_))) => denied = true,
            Ok(panel) => {
                for ctrl in &panel.controls {
                    match &ctrl.action {
                        ControlAction::Callback(cb) => match inst.invoke_callback(*cb, &mut host) {
                            Err(ScriptError::Host(HostError::PermissionDenied(_))) => {
                                denied = true;
                            }
                            Ok(()) => {}
                            Err(err) => return Err(runtime_diagnostic(file, &err)),
                        },
                        ControlAction::Command(cmd) => match host.run_command(cmd) {
                            Err(HostError::PermissionDenied(_)) => denied = true,
                            Ok(()) => {}
                            Err(err) => {
                                return Err(runtime_diagnostic(file, &ScriptError::Host(err)));
                            }
                        },
                        ControlAction::None => {}
                    }
                }
            }
            Err(err) => return Err(runtime_diagnostic(file, &err)),
        }
    }
    if module.has_entry(EntryExport::Open) {
        match inst.open_viewer(&mut host) {
            Err(ScriptError::Host(HostError::PermissionDenied(_))) => denied = true,
            Ok(_) => {}
            Err(err) => return Err(runtime_diagnostic(file, &err)),
        }
    }

    inst.close();
    if host.side_effect_count() != 0 {
        return Err(Diagnostic::new(
            file,
            "permissions",
            "IRIS-PLUGIN-001",
            "ungranted script execution produced host side effects",
            "Ensure every host mutation requires an explicit granted capability.",
        ));
    }
    if !declared.is_empty() && !denied {
        return Err(Diagnostic::new(
            file,
            "permissions",
            "IRIS-PLUGIN-001",
            "declared permissions were not enforced prior to grant",
            "Ensure script actions fail closed when permissions are not granted.",
        ));
    }
    Ok(json!({
        "passed": true,
        "denied_without_grant": denied,
        "side_effects": host.side_effect_count()
    }))
}

fn first_numeric_state(state: &BTreeMap<String, Value>) -> Option<(String, i64)> {
    state
        .iter()
        .find_map(|(k, v)| v.as_i64().map(|n| (k.clone(), n)))
}

fn check_sandbox_isolation(file: &str) -> Result<Value, Diagnostic> {
    // 1. Fuel / infinite-loop trap (uncatchable even inside try/catch).
    let fuel_limits = Limits {
        max_steps: 500,
        ..Limits::default()
    };
    let loop_mod = CompiledModule::compile(
        "export function run() { try { while (true) {} } catch (_) {} }",
        &fuel_limits,
    )
    .map_err(|e| runtime_diagnostic(file, &e))?;
    let mut host = CliHostBridge::new(1, BTreeSet::new(), None);
    let mut loop_inst = ScriptInstance::new(&loop_mod, fuel_limits, &mut host)
        .map_err(|e| runtime_diagnostic(file, &e))?;
    let fuel_trapped = matches!(
        loop_inst.run(&mut host),
        Err(ScriptError::StepLimitExceeded { .. })
    );
    loop_inst.close();

    // 2. Heap / OOM trap under bounded memory budget.
    let heap_limits = Limits {
        max_heap_bytes: 16 * 1024,
        max_string_bytes: 1024,
        max_collection_len: 256,
        ..Limits::default()
    };
    let oom_mod = CompiledModule::compile(
        r#"export function run() { const chunks = []; const block = "x".repeat(512); for (let i = 0; i < 64; i++) { chunks.push(block + i); } }"#,
        &heap_limits,
    )
    .map_err(|e| runtime_diagnostic(file, &e))?;
    let mut oom_inst = ScriptInstance::new(&oom_mod, heap_limits, &mut host)
        .map_err(|e| runtime_diagnostic(file, &e))?;
    let oom_trapped = matches!(
        oom_inst.run(&mut host),
        Err(ScriptError::HeapLimitExceeded { .. }
            | ScriptError::StringLimitExceeded { .. }
            | ScriptError::CollectionLimitExceeded { .. })
    );
    oom_inst.close();

    // 3. Forbidden globals (`Deno`, `fetch`) and prototype escapes (`__proto__` static & dynamic).
    let std_limits = Limits::default();
    let deno_blocked = matches!(
        CompiledModule::compile("export function run() { return Deno; }", &std_limits),
        Err(ScriptError::ForbiddenGlobal { ref name, .. }) if name == "Deno"
    );
    let fetch_blocked = matches!(
        CompiledModule::compile(
            r#"export function run() { return fetch("https://example.invalid"); }"#,
            &std_limits
        ),
        Err(ScriptError::ForbiddenGlobal { ref name, .. }) if name == "fetch"
    );
    let proto_static_blocked = matches!(
        CompiledModule::compile("export function run(o) { return o.__proto__; }", &std_limits),
        Err(ScriptError::ForbiddenProperty { ref name, .. }) if name == "__proto__"
    );
    let proto_dynamic_mod = CompiledModule::compile(
        r#"export function run() { const k = "__pro" + "to__"; return ({})[k]; }"#,
        &std_limits,
    )
    .map_err(|e| runtime_diagnostic(file, &e))?;
    let mut proto_inst = ScriptInstance::new(&proto_dynamic_mod, std_limits, &mut host)
        .map_err(|e| runtime_diagnostic(file, &e))?;
    let proto_dynamic_blocked = matches!(
        proto_inst.run(&mut host),
        Err(ScriptError::ForbiddenProperty { ref name, .. }) if name == "__proto__"
    );
    proto_inst.close();

    if !(fuel_trapped
        && oom_trapped
        && deno_blocked
        && fetch_blocked
        && proto_static_blocked
        && proto_dynamic_blocked)
    {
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
        "prototype_escape_blocked": proto_static_blocked && proto_dynamic_blocked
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
        return Err(Diagnostic::new(
            file,
            "entry",
            "IRIS-PLUGIN-001",
            "script exports no recognized entry function",
            "Export activate, run, panel or open from the script.",
        ));
    }

    let declared = declared_capabilities(manifest);

    // 1. Permission refusal before grant (zero host side effects).
    let perm_check = check_permission_refusal(file, &module, &declared, limits)?;

    // 2. Semantic control validation + live execution with declared grants.
    let mut exec_host = CliHostBridge::new(1, declared.clone(), None);
    let mut exec_inst = ScriptInstance::new(&module, limits, &mut exec_host)
        .map_err(|err| runtime_diagnostic(file, &err))?;
    let mut validated_controls = Vec::new();
    if module.has_entry(EntryExport::Panel) {
        if !exec_host.has_panel_grant() {
            return Err(Diagnostic::new(
                file,
                "permissions",
                "IRIS-PLUGIN-001",
                "panel script missing UI surface capability declaration",
                "Declare ui_sidebar (or another UI surface capability) in plugin.json.",
            ));
        }
        let panel = exec_inst
            .render_panel_output(&mut exec_host)
            .map_err(|err| runtime_diagnostic(file, &err))?;
        screen::validate_control_set(file, &panel.controls)?;
        for ctrl in &panel.controls {
            match &ctrl.action {
                ControlAction::Callback(cb) => {
                    exec_inst
                        .invoke_callback(*cb, &mut exec_host)
                        .map_err(|err| runtime_diagnostic(file, &err))?;
                }
                ControlAction::Command(cmd) => {
                    exec_host
                        .run_command(cmd)
                        .map_err(|err| runtime_diagnostic(file, &ScriptError::Host(err)))?;
                }
                ControlAction::None => {}
            }
        }
        let updated = exec_inst
            .render_panel_output(&mut exec_host)
            .map_err(|err| runtime_diagnostic(file, &err))?;
        screen::validate_control_set(file, &updated.controls)?;
        validated_controls = updated.controls;
    } else if module.has_entry(EntryExport::Open) {
        let viewer = exec_inst
            .open_viewer(&mut exec_host)
            .map_err(|err| runtime_diagnostic(file, &err))?;
        screen::validate_control_set(file, &viewer.controls)?;
        validated_controls = viewer.controls;
    } else if module.has_entry(EntryExport::Run) {
        exec_inst
            .run(&mut exec_host)
            .map_err(|err| runtime_diagnostic(file, &err))?;
    } else if module.has_entry(EntryExport::Activate) {
        exec_inst
            .activate(&mut exec_host)
            .map_err(|err| runtime_diagnostic(file, &err))?;
    }
    exec_inst.close();

    // 3. Dual-window independent media state (start at 1, survive seek, reset on reopen)
    //    + 4. Late callback after window close rejected (`ScriptError::Closed`, zero side effects).
    let mut win1_host = CliHostBridge::new(1, declared.clone(), None);
    let mut win2_host = CliHostBridge::new(2, declared.clone(), None);
    let mut win1_inst = ScriptInstance::new(&module, limits, &mut win1_host)
        .map_err(|err| runtime_diagnostic(file, &err))?;
    let mut win2_inst = ScriptInstance::new(&module, limits, &mut win2_host)
        .map_err(|err| runtime_diagnostic(file, &err))?;

    // Window 1 action #1 (load_gen 1, position 0.0)
    let _ = drive_primary_step(file, &module, &mut win1_inst, &mut win1_host)?;
    let win1_first_state = win1_host.media_state().clone();
    let win1_first_num = first_numeric_state(&win1_first_state);

    // Seek Window 1 on same load (load_gen stays 1) -> state MUST survive seek!
    win1_host.seek(42.5);
    let _ = drive_primary_step(file, &module, &mut win1_inst, &mut win1_host)?;
    let win1_seek_state = win1_host.media_state().clone();
    let win1_seek_num = first_numeric_state(&win1_seek_state);

    // Window 2 action #1 (independent load_gen 1) -> MUST start fresh without Window 1 leakage!
    let _ = drive_primary_step(file, &module, &mut win2_inst, &mut win2_host)?;
    let win2_first_state = win2_host.media_state().clone();
    let win2_first_num = first_numeric_state(&win2_first_state);

    // Reopen Window 1 (load_gen increments to 2, media state resets) -> MUST reset to 1!
    win1_host.reopen();
    let win1_callbacks = drive_primary_step(file, &module, &mut win1_inst, &mut win1_host)?;
    let win1_reopen_state = win1_host.media_state().clone();
    let win1_reopen_num = first_numeric_state(&win1_reopen_state);

    if let Some((key, first_val)) = &win1_first_num {
        let seek_val = win1_seek_num
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| *v);
        let win2_val = win2_first_num
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| *v);
        let reopen_val = win1_reopen_num
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| *v);
        let win2_still = win2_host.media_state().get(key).and_then(Value::as_i64);
        if *first_val != 1
            || seek_val != Some(2)
            || win2_val != Some(1)
            || reopen_val != Some(1)
            || win2_still != Some(1)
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
    let win1_calls_before = win1_host.host_calls();
    let win1_toasts_before = win1_host.toasts().len();
    let win1_cmds_before = win1_host.commands().len();
    let win2_state_before = win2_host.media_state().clone();
    let win2_toasts_before = win2_host.toasts().len();

    let late_cb = win1_callbacks.first().copied().unwrap_or(CallbackId(1));
    let late_cb_err = win1_inst.invoke_callback(late_cb, &mut win1_host);
    let late_entry_err = if module.has_entry(EntryExport::Panel) {
        win1_inst.render_panel(&mut win1_host).map(|_| ())
    } else if module.has_entry(EntryExport::Run) {
        win1_inst.run(&mut win1_host)
    } else if module.has_entry(EntryExport::Activate) {
        win1_inst.activate(&mut win1_host)
    } else {
        win1_inst.open_viewer(&mut win1_host).map(|_| ())
    };

    if late_cb_err != Err(ScriptError::Closed)
        || late_entry_err != Err(ScriptError::Closed)
        || win1_host.host_calls() != win1_calls_before
        || win1_host.toasts().len() != win1_toasts_before
        || win1_host.commands().len() != win1_cmds_before
        || win2_host.media_state() != &win2_state_before
        || win2_host.toasts().len() != win2_toasts_before
    {
        return Err(Diagnostic::new(
            file,
            "lifecycle",
            "IRIS-PLUGIN-004",
            "late callback after window close was not rejected cleanly",
            "Closed script instances must return ScriptError::Closed with zero host side effects.",
        ));
    }

    // Confirm Window 2 is STILL open and functional after Window 1 closed.
    let _ = drive_primary_step(file, &module, &mut win2_inst, &mut win2_host)?;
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
                "commands": exec_host.commands(),
                "toasts": exec_host.toasts(),
                "media_state": exec_host.media_state(),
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
