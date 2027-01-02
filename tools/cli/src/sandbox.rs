//! Real sandboxed script execution (`runtime_executed: true`) backed by `iris-script`.
//! Enforces capability grants, per-(window, load_gen) media state isolation,
//! semantic control gates, late-callback rejection after close, and hard sandbox budgets.
use crate::{
    Diagnostic, PLUGIN_API_VERSION,
    input::Deadline,
    samples::{self, capability_name},
    screen::{self, sanitize_text},
    session::Options,
    viewer::{self, Cursor, SampleFile},
};
use iris_api::v2::Capability;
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

const MAX_MEDIA_KEYS: usize = 64;
const MAX_MEDIA_VALUE_BYTES: usize = 16 * 1024;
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
            | Capability::UiDockPanel
    )
}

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
    if key.is_empty()
        || key.len() > 128
        || key
            .chars()
            .any(|c| c.is_control() || iris_api::is_bidi_control(c))
    {
        return Err(invalid_arg("invalid media_state key"));
    }
    Ok(())
}

struct ByteCounter {
    used: usize,
    limit: usize,
}

impl std::io::Write for ByteCounter {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.used = self.used.saturating_add(buf.len());
        if self.used > self.limit {
            return Err(std::io::Error::other("byte limit exceeded"));
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct CliHostBridge {
    window_id: u64,
    load_gen: u64,
    position_secs: f64,
    grants: BTreeSet<Capability>,
    media_state: BTreeMap<String, Value>,
    max_commands: usize,
    call_commands: usize,
    commands: Vec<String>,
    toasts: Vec<String>,
    resource: Option<Cursor>,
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
            max_commands: Limits::default().max_commands,
            call_commands: 0,
            commands: Vec::new(),
            toasts: Vec::new(),
            resource: None,
            deadline,
            host_calls: AtomicUsize::new(0),
        }
    }

    fn begin_call(&mut self) {
        self.call_commands = 0;
    }

    fn check_command_budget(&mut self) -> Result<(), HostError> {
        if self.call_commands >= self.max_commands {
            return Err(HostError::LimitExceeded(format!(
                "script exceeded host command budget ({})",
                self.max_commands
            )));
        }
        self.call_commands += 1;
        Ok(())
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
        self.check_command_budget()?;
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
        let mut counter = ByteCounter {
            used: 0,
            limit: MAX_MEDIA_VALUE_BYTES,
        };
        serde_json::to_writer(&mut counter, &value).map_err(|_| {
            HostError::LimitExceeded("media_state value exceeded 16 KiB limit".into())
        })?;
        let exists = self.media_state.contains_key(key);
        if !exists && self.media_state.len() >= MAX_MEDIA_KEYS {
            return Err(HostError::LimitExceeded(format!(
                "media_state exceeded key limit ({MAX_MEDIA_KEYS})"
            )));
        }
        if let Some(slot) = self.media_state.get_mut(key) {
            *slot = value;
        } else {
            self.media_state.insert(key.to_owned(), value);
        }
        Ok(())
    }

    fn toast(&mut self, text: &str) -> Result<(), HostError> {
        self.host_calls.fetch_add(1, Ordering::SeqCst);
        self.require(Capability::Notifications, "ui.toast")?;
        if text.trim().is_empty()
            || text.len() > MAX_TOAST_BYTES
            || text
                .chars()
                .any(|c| c.is_control() || iris_api::is_bidi_control(c))
        {
            return Err(invalid_arg(
                "toast text must be non-empty single-line text within 1024 bytes",
            ));
        }
        self.check_command_budget()?;
        self.toasts.push(text.to_owned());
        Ok(())
    }

    fn read_text(&mut self, max_bytes: usize) -> Result<String, HostError> {
        self.host_calls.fetch_add(1, Ordering::SeqCst);
        self.require(Capability::ReadSelectedResource, "resource.readText")?;
        self.resource
            .as_mut()
            .ok_or_else(|| HostError::PermissionDenied("no selected resource".into()))?
            .read_text(max_bytes)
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
        | ScriptError::Host(HostError::LimitExceeded(_))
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
        _ => return samples::compile_error(file, err).during_execution(),
    };
    Diagnostic::new(file, field, code, reason, hint).during_execution()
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

fn new_inst(
    file: &str,
    module: &CompiledModule,
    limits: Limits,
    host: &mut CliHostBridge,
) -> Result<ScriptInstance, Diagnostic> {
    host.begin_call();
    ScriptInstance::new(module, limits, host).map_err(|e| runtime_diagnostic(file, &e))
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
        options: &Options,
    ) -> Result<Self, Diagnostic> {
        let limits = Limits::default();
        let module = CompiledModule::compile(js_source, &limits)
            .map_err(|e| samples::compile_error(file, &e))?;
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
        let invocations = &options.invocations;
        let mut host = CliHostBridge::new(1, grants, Some(options.deadline.clone()));
        if manifest.get("viewer").is_some() {
            if invocations.iter().any(|target| target != "open") {
                return Err(Diagnostic::new(
                    file,
                    "invoke",
                    "IRIS-PLUGIN-003",
                    "a read-only viewer only supports open",
                    "Use --invoke open to repeat a fresh, isolated opening.",
                ));
            }
            let cursor = select_viewer(file, manifest, &host.grants, options.sample_file.as_ref())?;
            let mut open = || open_checked_viewer(file, manifest, &module, &mut host, &cursor);
            let mut opened = open()?;
            for _ in invocations {
                opened = open()?;
            }
            return Ok(Self {
                instance: opened.0,
                host,
                entries,
                command_ids,
                panel: None,
                viewer: Some(opened.1),
                invocations: invocations
                    .iter()
                    .map(|target| InvocationRecord {
                        target: target.clone(),
                        kind: "open",
                    })
                    .collect(),
            });
        }
        if options.sample_file.is_some() {
            return Err(viewer::wrong_target());
        }
        let instance = new_inst(file, &module, limits, &mut host)?;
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
        } else if invocations.is_empty() {
            if live.has_entry(EntryExport::Run) {
                live.invoke(file, "run")?;
            } else if live.has_entry(EntryExport::Activate) {
                live.invoke(file, "activate")?;
            }
        }
        for target in invocations {
            live.invoke(file, target)
                .map_err(Diagnostic::during_execution)?;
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

    fn invoke(&mut self, file: &str, target: &str) -> Result<(), Diagnostic> {
        let control_action = self
            .panel
            .as_ref()
            .and_then(|p| p.controls.iter().find(|c| c.id == target))
            .map(|c| (c.disabled, c.action.clone()));
        let map_err = |e| runtime_diagnostic(file, &e);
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
                ControlAction::Callback(cb) => {
                    self.host.begin_call();
                    self.instance
                        .invoke_callback(cb, &mut self.host)
                        .map_err(map_err)?;
                    "callback"
                }
                ControlAction::Command(cmd) => {
                    self.host.begin_call();
                    self.host
                        .run_command(&cmd)
                        .map_err(|e| map_err(ScriptError::Host(e)))?;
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
                self.host.begin_call();
                self.instance.run(&mut self.host).map_err(map_err)?;
                "run"
            } else if (target == "activate" || is_cmd) && self.has_entry(EntryExport::Activate) {
                self.host.begin_call();
                self.instance.activate(&mut self.host).map_err(map_err)?;
                "activate"
            } else {
                return Err(Diagnostic::new(
                    file,
                    "invoke",
                    "IRIS-PLUGIN-003",
                    "unknown control or script entry target",
                    "Pass a rendered control id, declared command id, or entry name (activate or run).",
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
        )
        .during_execution());
    }
    host.begin_call();
    let output = inst
        .render_panel_output(host)
        .map_err(|err| runtime_diagnostic(file, &err))?;
    screen::validate_panel_output(file, &output).map_err(Diagnostic::during_execution)?;
    Ok(output)
}

fn select_viewer(
    file: &str,
    manifest: &Value,
    grants: &BTreeSet<Capability>,
    sample: Option<&SampleFile>,
) -> Result<Cursor, Diagnostic> {
    if !grants.contains(&Capability::ReadSelectedResource) {
        return Err(perm_err(
            file,
            "permission denied: viewer requires read_selected_resource",
            "Declare and grant read_selected_resource for viewer scripts.",
        ));
    }
    Cursor::select(manifest, sample)
}

fn open_checked_viewer(
    file: &str,
    manifest: &Value,
    module: &CompiledModule,
    host: &mut CliHostBridge,
    cursor: &Cursor,
) -> Result<(ScriptInstance, ViewerOutput), Diagnostic> {
    // Runner::submit_viewer grants only this invocation, even for a package
    // that separately declares commands/panels. Never lend those capabilities.
    host.grants
        .retain(|cap| *cap == Capability::ReadSelectedResource);
    let mut inst = new_inst(file, module, Limits::default(), host)?;
    host.resource = Some(cursor.clone());
    host.begin_call();
    let result = inst.open_viewer(host);
    inst.close();
    let read = host.resource.take().is_some_and(|cursor| cursor.was_read());
    let output = result.map_err(|err| match err {
        ScriptError::Host(HostError::InvalidArgument(_)) => Diagnostic::new(
            "sample",
            "sample_file",
            "IRIS-PLUGIN-003",
            "invalid text range in viewer sample",
            "Use UTF-8 and a positive maxBytes.",
        )
        .during_execution(),
        _ => runtime_diagnostic(file, &err),
    })?;
    if !read {
        return Err(Diagnostic::new(
            file,
            "viewer.blocks",
            "IRIS-PLUGIN-003",
            "viewer returned without reading the selected resource",
            "Call view.resource.readText() in open(view) before returning a page.",
        )
        .during_execution());
    }
    viewer::validate_page(file, manifest["name"].as_str().unwrap_or_default(), &output)
        .map_err(Diagnostic::during_execution)?;
    Ok((inst, output))
}

fn run_control_actions(
    controls: &[ControlDescriptor],
    inst: &mut ScriptInstance,
    host: &mut CliHostBridge,
    mut handle: impl FnMut(Result<(), ScriptError>) -> Result<(), Diagnostic>,
) -> Result<(), Diagnostic> {
    for ctrl in controls {
        match &ctrl.action {
            ControlAction::Callback(cb) => {
                host.begin_call();
                handle(inst.invoke_callback(*cb, host))?;
            }
            ControlAction::Command(cmd) => {
                host.begin_call();
                handle(host.run_command(cmd).map_err(ScriptError::Host))?;
            }
            ControlAction::None => {}
        }
    }
    Ok(())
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
        host.begin_call();
        inst.run(host).map_err(map_err)?;
        return if module.has_entry(EntryExport::Panel) {
            Ok(render_checked_panel(file, inst, host)?.controls)
        } else {
            Ok(Vec::new())
        };
    }
    if module.has_entry(EntryExport::Panel) {
        let panel = render_checked_panel(file, inst, host)?;
        run_control_actions(&panel.controls, inst, host, |r| r.map_err(map_err))?;
        return Ok(render_checked_panel(file, inst, host)?.controls);
    }
    if module.has_entry(EntryExport::Run) {
        host.begin_call();
        inst.run(host).map_err(map_err)?;
    } else if module.has_entry(EntryExport::Activate) {
        host.begin_call();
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
    let mut inst = new_inst(file, module, limits, &mut host)?;
    let mut denied = false;
    if module.has_entry(EntryExport::Run) {
        host.begin_call();
        check_denied(file, inst.run(&mut host), &mut denied)?;
    }
    if module.has_entry(EntryExport::Activate) {
        host.begin_call();
        check_denied(file, inst.activate(&mut host), &mut denied)?;
    }
    if module.has_entry(EntryExport::Panel) {
        denied |= declared.iter().copied().any(is_ui_surface_capability);
        host.begin_call();
        if let Some(panel) = check_denied(file, inst.render_panel_output(&mut host), &mut denied)? {
            run_control_actions(&panel.controls, &mut inst, &mut host, |r| {
                check_denied(file, r, &mut denied).map(drop)
            })?;
        }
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
    Ok(json!({ "passed": true, "denied_without_grant": denied, "side_effects": 0 }))
}

fn check_sandbox_isolation(file: &str) -> Result<Value, Diagnostic> {
    static PROBES: OnceLock<(
        Limits,
        CompiledModule,
        Limits,
        CompiledModule,
        CompiledModule,
    )> = OnceLock::new();
    let (fuel_lim, loop_mod, heap_lim, oom_mod, proto_mod) = PROBES.get_or_init(|| {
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
        let compile = |s, l| CompiledModule::compile(s, l).expect("valid probe");
        (
            fuel,
            compile("export function run() { try { while (true) {} } catch (_) {} }", &fuel),
            heap,
            compile(
                r#"export function run() { const c = []; const b = "x".repeat(512); for (let i = 0; i < 64; i++) c.push(b + i); }"#,
                &heap,
            ),
            compile(
                r#"export function run() { const k = "__pro" + "to__"; return ({})[k]; }"#,
                &Limits::default(),
            ),
        )
    });
    let std_lim = Limits::default();
    let mut host = CliHostBridge::new(1, BTreeSet::new(), None);
    let mut run_probe =
        |m: &CompiledModule, l: Limits| -> Result<Result<(), ScriptError>, Diagnostic> {
            let mut inst = new_inst(file, m, l, &mut host)?;
            let res = inst.run(&mut host);
            inst.close();
            Ok(res)
        };
    let fuel_ok = matches!(
        run_probe(loop_mod, *fuel_lim)?,
        Err(ScriptError::StepLimitExceeded { .. })
    );
    let oom_ok = matches!(
        run_probe(oom_mod, *heap_lim)?,
        Err(ScriptError::HeapLimitExceeded { .. }
            | ScriptError::StringLimitExceeded { .. }
            | ScriptError::CollectionLimitExceeded { .. })
    );
    let globals_ok = [
        ("export function run() { return Deno; }", "Deno"),
        (r#"export function run() { return fetch("https://example.invalid"); }"#, "fetch"),
    ]
    .into_iter()
    .all(|(src, exp)| {
        matches!(CompiledModule::compile(src, &std_lim), Err(ScriptError::ForbiddenGlobal { ref name, .. }) if name == exp)
    });
    let proto_ok = matches!(
        CompiledModule::compile("export function run(o) { return o.__proto__; }", &std_lim),
        Err(ScriptError::ForbiddenProperty { ref name, .. }) if name == "__proto__"
    ) && matches!(
        run_probe(proto_mod, std_lim)?,
        Err(ScriptError::ForbiddenProperty { ref name, .. }) if name == "__proto__"
    );
    if !(fuel_ok && oom_ok && globals_ok && proto_ok) {
        return Err(Diagnostic::new(
            file,
            "sandbox",
            "IRIS-PLUGIN-004",
            "sandbox isolation self-check failed",
            "Verify iris-script fuel, heap, global and prototype guards.",
        ));
    }
    Ok(json!({
        "passed": true, "fuel_trap": true, "oom_trap": true,
        "forbidden_globals_blocked": ["Deno", "fetch"], "prototype_escape_blocked": true
    }))
}

fn test_viewer(
    file: &str,
    module: &CompiledModule,
    manifest: &Value,
    archive_report: Option<&Value>,
    sample: Option<&SampleFile>,
) -> Result<Value, Diagnostic> {
    let declared = declared_capabilities(manifest);
    let cursor = select_viewer(file, manifest, &declared, sample)?;
    // Exercise the bridge without binding the sample to the ungranted VM.
    let mut denied = CliHostBridge::new(1, BTreeSet::new(), None);
    let mut inst = new_inst(file, module, Limits::default(), &mut denied)?;
    denied.begin_call();
    let rejected = inst.open_viewer(&mut denied);
    inst.close();
    if !matches!(
        rejected,
        Err(ScriptError::Host(HostError::PermissionDenied(_)))
    ) || denied.side_effects() != 0
    {
        return Err(perm_err(
            file,
            "ungranted viewer access was not refused",
            "Verify that readText requires a one-shot read_selected_resource grant.",
        )
        .during_execution());
    }

    let mut first = CliHostBridge::new(1, declared.clone(), None);
    let (mut closed, page) = open_checked_viewer(file, manifest, module, &mut first, &cursor)?;
    let mut second = CliHostBridge::new(2, declared, None);
    open_checked_viewer(file, manifest, module, &mut second, &cursor)?;
    let before = first.host_calls.load(Ordering::SeqCst);
    if closed.open_viewer(&mut first) != Err(ScriptError::Closed)
        || closed.invoke_callback(CallbackId(1), &mut first) != Err(ScriptError::Closed)
        || first.host_calls.load(Ordering::SeqCst) != before
    {
        return Err(Diagnostic::new(
            file,
            "lifecycle",
            "IRIS-PLUGIN-004",
            "viewer remained callable after close",
            "Ensure each opening owns one short-lived viewer instance.",
        )
        .during_execution());
    }
    open_checked_viewer(file, manifest, module, &mut second, &cursor)?;

    Ok(json!({
        "ok": true, "scope": "script_sandbox_test", "api_version": PLUGIN_API_VERSION,
        "runtime_executed": true, "id": manifest["id"], "version": manifest["version"],
        "grants": first.grant_names(),
        "checks": {
            "permission_refusal_before_grant": { "passed": true, "denied_without_grant": true, "side_effects": 0 },
            "semantic_controls_and_execution": { "passed": true, "controls": page.controls, "viewer_blocks": page.blocks },
            "dual_window_viewer": { "passed": true, "window1_closed": true, "window2_reopened": true },
            "late_callback_after_close": { "passed": true, "error": "Closed", "side_effects": 0, "window2_unaffected": true },
            "sandbox_isolation": check_sandbox_isolation(file)?,
        },
        "archive": archive_report, "diagnostics": [],
    }))
}

pub(crate) fn run_script_tests(
    file: &str,
    manifest: &Value,
    js_source: &str,
    archive_report: Option<&Value>,
    sample: Option<&SampleFile>,
) -> Result<Value, Diagnostic> {
    screen::preview_permissions(manifest)?;
    let limits = Limits::default();
    let module = CompiledModule::compile(js_source, &limits)
        .map_err(|e| samples::compile_error(file, &e))?;
    if module.entry_exports().is_empty() {
        return Err(missing_entry_diag(file));
    }
    if manifest.get("viewer").is_some() {
        return test_viewer(file, &module, manifest, archive_report, sample);
    }
    if sample.is_some() {
        return Err(viewer::wrong_target());
    }
    let declared = declared_capabilities(manifest);
    let perm_check = check_permission_refusal(file, &module, &declared, limits)
        .map_err(Diagnostic::during_execution)?;

    let mut exec_host = CliHostBridge::new(1, declared.clone(), None);
    let mut exec_inst = new_inst(file, &module, limits, &mut exec_host)?;
    let validated_controls = execute_primary(file, &module, &mut exec_inst, &mut exec_host, true)?;
    exec_inst.close();

    let mut win1_host = CliHostBridge::new(1, declared.clone(), None);
    let mut win2_host = CliHostBridge::new(2, declared, None);
    let mut win1_inst = new_inst(file, &module, limits, &mut win1_host)?;
    let mut win2_inst = new_inst(file, &module, limits, &mut win2_host)?;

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
        let num = |s: &BTreeMap<String, Value>| s.get(key).and_then(Value::as_i64);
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
            ).during_execution());
        }
    }

    win1_inst.close();
    let snap_of = |h1: &CliHostBridge, h2: &CliHostBridge| {
        (
            h1.host_calls.load(Ordering::SeqCst),
            h1.toasts.len(),
            h1.commands.len(),
            h2.media_state.clone(),
            h2.toasts.len(),
        )
    };
    let snap = snap_of(&win1_host, &win2_host);
    let late_cb = win1_controls
        .iter()
        .find_map(|c| match c.action {
            ControlAction::Callback(cb) => Some(cb),
            _ => None,
        })
        .unwrap_or(CallbackId(1));
    let late_entry = if module.has_entry(EntryExport::Panel) {
        win1_inst.render_panel(&mut win1_host).map(drop)
    } else if module.has_entry(EntryExport::Run) {
        win1_inst.run(&mut win1_host)
    } else {
        win1_inst.activate(&mut win1_host)
    };
    if win1_inst.invoke_callback(late_cb, &mut win1_host) != Err(ScriptError::Closed)
        || late_entry != Err(ScriptError::Closed)
        || snap_of(&win1_host, &win2_host) != snap
    {
        return Err(Diagnostic::new(
            file,
            "lifecycle",
            "IRIS-PLUGIN-004",
            "late callback after window close was not rejected cleanly",
            "Closed script instances must return ScriptError::Closed with zero host side effects.",
        )
        .during_execution());
    }

    let _ = execute_primary(file, &module, &mut win2_inst, &mut win2_host, false)?;
    win2_inst.close();
    let isolation_check = check_sandbox_isolation(file)?;

    Ok(json!({
        "ok": true, "scope": "script_sandbox_test", "api_version": PLUGIN_API_VERSION,
        "runtime_executed": true, "id": manifest["id"], "version": manifest["version"],
        "grants": exec_host.grant_names(),
        "checks": {
            "permission_refusal_before_grant": perm_check,
            "semantic_controls_and_execution": {
                "passed": true, "controls": validated_controls, "commands": exec_host.commands,
                "toasts": exec_host.toasts, "media_state": exec_host.media_state,
            },
            "dual_window_media_state": {
                "passed": true, "window1_first": win1_first_state,
                "window1_after_seek": win1_seek_state, "window2_first": win2_first_state,
                "window1_after_reopen": win1_reopen_state, "window2_isolated": true,
            },
            "late_callback_after_close": {
                "passed": true, "error": "Closed", "side_effects": 0, "window2_unaffected": true,
            },
            "sandbox_isolation": isolation_check,
        },
        "archive": archive_report, "diagnostics": [],
    }))
}
