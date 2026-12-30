//! Static validation and V2 manifest synthesis for lightweight single-file JS,
//! TS, JSX and TSX author sources. Compilation NEVER executes script code.
use super::{Diagnostic, MANIFEST, Position, SCRIPT, input, json};
use iris_api::{
    ApiVersion, PLUGIN_API_VERSION, is_reserved_official_id, is_valid_id,
    v2::{Capability, Manifest},
    validate_single_line,
};
use iris_script::{CompiledModule, EntryExport, Limits, ScriptError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json as json_val};
use std::collections::BTreeSet;

/// Host commands supported by the unified script HostBridge contract.
pub(crate) const ALLOWED_HOST_COMMANDS: &[&str] = &[
    "bookmark.add",
    "playback.toggle",
    "playback.play",
    "playback.pause",
    "playback.seek",
];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Workspace {
    layout: Vec<String>,
    button: Button,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Button {
    id: String,
    role: String,
    label: String,
    command: String,
}

pub(super) fn workspace(data: &[u8], wire: &Value) -> Result<&'static str, Diagnostic> {
    let Workspace { layout, button } = json::typed(MANIFEST, "workspace", data, wire)?;
    if button.role != "button"
        || !is_valid_id(&button.id)
        || matches!(button.id.as_str(), "close" | "restore")
    {
        return Err(Diagnostic::new(
            MANIFEST,
            "button",
            "IRIS-UI-003",
            "invalid button role or identifier",
            "Give the button a distinct control ID and the button role.",
        ));
    }
    if button.label.trim().is_empty() || validate_single_line(&button.label, 256).is_err() {
        return Err(Diagnostic::new(
            MANIFEST,
            "button.label",
            "IRIS-UI-002",
            "invalid accessible name",
            "Supply a non-empty, single-line label within 256 bytes.",
        ));
    }
    if !ALLOWED_HOST_COMMANDS.contains(&button.command.as_str()) {
        return Err(Diagnostic::new(
            MANIFEST,
            "button.command",
            "IRIS-UI-003",
            "unknown sample action",
            "Use a supported host command such as bookmark.add.",
        ));
    }
    let slots: BTreeSet<_> = layout.iter().map(String::as_str).collect();
    if layout.len() != 3 || slots != BTreeSet::from(["restore", "close", button.id.as_str()]) {
        return Err(Diagnostic::new(
            MANIFEST,
            "layout",
            "IRIS-UI-003",
            "missing or duplicate slot",
            "Place restore, close and the declared button exactly once each.",
        ));
    }
    Ok("workspace_sample")
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScriptHeader {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Vec<Capability>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contributes: Option<Contribution>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Contribution {
    Commands(Vec<String>),
    Viewers(Vec<Viewer>),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Viewer {
    pub id: String,
    pub extensions: Vec<String>,
    pub intents: Vec<String>,
}

/// Capabilities permitted in single-file script headers and offline sandboxed sessions.
pub(crate) fn is_allowed_script_capability(cap: Capability) -> bool {
    matches!(
        cap,
        Capability::Annotations
            | Capability::ControlPlayback
            | Capability::Notifications
            | Capability::ReadState
            | Capability::ReadSelectedResource
            | Capability::UiSidebar
            | Capability::UiDockPanel
            | Capability::UiToolbar
            | Capability::UiModal
            | Capability::UiOverlay
            | Capability::UiStatus
            | Capability::UiTheme
    )
}

pub(crate) fn capability_name(cap: Capability) -> &'static str {
    match cap {
        Capability::ReadState => "read_state",
        Capability::ControlPlayback => "control_playback",
        Capability::MediaSource => "media_source",
        Capability::UrlResolver => "url_resolver",
        Capability::MediaEnhance => "media_enhance",
        Capability::Annotations => "annotations",
        Capability::Secrets => "secrets",
        Capability::Notifications => "notifications",
        Capability::UiSidebar => "ui_sidebar",
        Capability::UiDockPanel => "ui_dock_panel",
        Capability::UiTextChanges => "ui_text_changes",
        Capability::InsertVideoFrame => "insert_video_frame",
        Capability::ReadSubtitleCue => "read_subtitle_cue",
        Capability::TranscribeAudio => "transcribe_audio",
        Capability::ReadMediaAudio => "read_media_audio",
        Capability::ReadLocalFiles => "read_local_files",
        Capability::ReadSelectedResource => "read_selected_resource",
        Capability::UiStatus => "ui_status",
        Capability::UiOverlay => "ui_overlay",
        Capability::UiToolbar => "ui_toolbar",
        Capability::UiModal => "ui_modal",
        Capability::UiTheme => "ui_theme",
        Capability::NetHttp => "net_http",
        Capability::UploadSelection => "upload_selection",
        Capability::NetWs => "net_ws",
        Capability::NetTcp => "net_tcp",
        Capability::ReadChapters => "read_chapters",
        Capability::SubtitleTranslate => "subtitle_translate",
    }
}

pub(crate) fn parse_capability(name: &str) -> Option<Capability> {
    serde_json::from_value(Value::String(name.to_owned())).ok()
}

fn script_error(file: &str, field: &str, reason: &'static str, hint: &'static str) -> Diagnostic {
    let mut issue = Diagnostic::new(file, field, "IRIS-PLUGIN-001", reason, hint);
    if field != "$" {
        issue.position = Some(Position {
            line: if field == "entry" { 2 } else { 1 },
            column: 1,
        });
    }
    issue
}

/// Convert a static `iris_script::ScriptError` into a stable, redacted CLI diagnostic.
pub(crate) fn compile_error(file: &str, error: &ScriptError) -> Diagnostic {
    let (field, code, reason, hint) = match error {
        ScriptError::SourceTooLarge { .. } => (
            "source",
            "IRIS-PLUGIN-004",
            "script source exceeds the allowed size limit",
            "Keep the compiled plugin.js within 1 MiB.",
        ),
        ScriptError::ForbiddenGlobal { .. } => (
            "capabilities",
            "IRIS-PLUGIN-001",
            "forbidden ambient global in sandboxed script",
            "Remove ambient runtime globals such as Deno, fetch, process, window or eval.",
        ),
        ScriptError::ForbiddenProperty { .. } => (
            "capabilities",
            "IRIS-PLUGIN-001",
            "forbidden prototype escape property in script",
            "Do not access __proto__, prototype or constructor properties.",
        ),
        ScriptError::ForbiddenSyntax { .. } => (
            "capabilities",
            "IRIS-PLUGIN-001",
            "forbidden module import or dynamic syntax in script",
            "Keep the script self-contained with no import/re-export or with statements.",
        ),
        ScriptError::InvalidControl { .. } => (
            "controls",
            "IRIS-UI-002",
            "invalid semantic control or missing accessible name",
            "Every control must declare a distinct id, valid role and non-empty accessible label.",
        ),
        _ => (
            "source",
            "IRIS-PLUGIN-003",
            "script syntax or static validation failed",
            "Fix the JavaScript syntax error and re-run check.",
        ),
    };
    let mut diagnostic = Diagnostic::new(file, field, code, reason, hint);
    if let Some(span) = error.span() {
        diagnostic.position = Some(Position {
            line: span.line,
            column: span.column,
        });
    }
    diagnostic
}

/// Compile and statically validate ES JavaScript source via `iris_script` with ZERO execution.
pub(crate) fn compile_static(file: &str, text: &str) -> Result<CompiledModule, Diagnostic> {
    CompiledModule::compile(text, &Limits::default()).map_err(|err| compile_error(file, &err))
}

fn parse_and_validate_header(file: &str, raw: &str) -> Result<ScriptHeader, Diagnostic> {
    if raw.len() + input::PREFIX.len() > 1024 {
        return Err(script_error(
            file,
            "@iris",
            "oversized sample header",
            "Keep the first line within 1024 bytes.",
        ));
    }
    let data = raw.as_bytes();
    let header: ScriptHeader = json::parse(file, data)
        .and_then(|wire| json::typed(file, "@iris", data, &wire))
        .map_err(|mut issue| {
            if let Some(pos) = &mut issue.position {
                pos.column += input::PREFIX.len();
            }
            issue
        })?;
    if !is_valid_id(&header.id) || is_reserved_official_id(&header.id) {
        return Err(script_error(
            file,
            "id",
            "invalid or reserved script identifier",
            "Use a non-official plugin ID.",
        ));
    }
    if let Some(name) = &header.name
        && (name.trim().is_empty() || validate_single_line(name, 256).is_err())
    {
        return Err(script_error(
            file,
            "name",
            "invalid script display name",
            "Use a non-empty single-line display name within 256 bytes.",
        ));
    }
    if let Some(version) = &header.version {
        let Some(ApiVersion {
            major: 0, minor: 0, ..
        }) = ApiVersion::parse(version)
        else {
            return Err(script_error(
                file,
                "version",
                "script packages require a strict 0.0.x version",
                "Use a 0.0.x version such as 0.0.1.",
            ));
        };
    }
    if let Some(when) = &header.when
        && (when.trim().is_empty() || validate_single_line(when, 64).is_err())
    {
        return Err(script_error(
            file,
            "when",
            "invalid activation condition",
            "Use a non-empty single-line activation key such as media.active.",
        ));
    }
    if let Some(perms) = &header.permissions {
        let mut seen = BTreeSet::new();
        for &cap in perms {
            if !seen.insert(cap) || !is_allowed_script_capability(cap) {
                return Err(script_error(
                    file,
                    "permissions",
                    "duplicate or disallowed script header permission",
                    "Declare unique local script permissions only.",
                ));
            }
        }
    }
    if let Some(contributes) = &header.contributes {
        let mut ids = BTreeSet::new();
        match contributes {
            Contribution::Commands(list) => {
                if list.is_empty() || list.iter().any(|id| !is_valid_id(id) || !ids.insert(id)) {
                    return Err(script_error(
                        file,
                        "contributes.commands",
                        "invalid or duplicate command",
                        "Declare distinct command IDs.",
                    ));
                }
            }
            Contribution::Viewers(list) => {
                if list.is_empty()
                    || list.iter().any(|v| {
                        let mut extensions = BTreeSet::new();
                        !is_valid_id(&v.id)
                            || !ids.insert(&v.id)
                            || v.intents.as_slice() != ["view"]
                            || v.extensions.is_empty()
                            || v.extensions.iter().any(|ext| {
                                ext.is_empty()
                                    || !ext.bytes().all(|b| b.is_ascii_alphanumeric())
                                    || !extensions.insert(ext.to_ascii_lowercase())
                            })
                    })
                {
                    return Err(script_error(
                        file,
                        "contributes.viewers",
                        "invalid or duplicate viewer declaration",
                        "Use distinct viewer IDs, local extensions and the view intent.",
                    ));
                }
            }
        }
    }
    Ok(header)
}

/// Extract an optional `// @iris {...}` header from line 1 (used by JSX/TSX scripts
/// that may optionally specify custom metadata).
pub(crate) fn optional_header(file: &str, text: &str) -> Result<Option<ScriptHeader>, Diagnostic> {
    let first = text
        .lines()
        .next()
        .unwrap_or_default()
        .trim_end_matches('\r');
    let Some(raw) = first.strip_prefix(input::PREFIX) else {
        return Ok(None);
    };
    parse_and_validate_header(file, raw).map(Some)
}

/// Validate a TypeScript single-file header before Deno strips types.
pub(crate) fn typescript_header(bytes: &[u8]) -> Result<ScriptHeader, Diagnostic> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| script_error(SCRIPT, "$", "invalid UTF-8", "Save the script as UTF-8."))?;
    let (raw, body) = input::script(text).map_err(|reason| {
        script_error(
            SCRIPT,
            "@iris",
            reason,
            "Use one // @iris JSON header on the first line.",
        )
    })?;
    let header = parse_and_validate_header(SCRIPT, raw)?;
    let has_entry = match &header.contributes {
        Some(Contribution::Commands(_)) => {
            input::exports(body, "activate") || input::exports(body, "run")
        }
        Some(Contribution::Viewers(_)) => input::exports(body, "open"),
        None => {
            input::exports(body, "run")
                || input::exports(body, "activate")
                || input::exports(body, "panel")
        }
    };
    if !has_entry {
        return Err(script_error(
            SCRIPT,
            "entry",
            "missing leading named export",
            "Start the script body with an exported activate/run function for commands or open for viewers.",
        ));
    }
    Ok(header)
}

/// Statically validate a single-file JavaScript script: `// @iris` header +
/// full `iris_script::CompiledModule::compile` (ZERO execution!).
pub(crate) fn javascript_checked(
    file: &str,
    bytes: &[u8],
) -> Result<(ScriptHeader, CompiledModule), Diagnostic> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| script_error(file, "$", "invalid UTF-8", "Save the script as UTF-8."))?;
    let (raw, _body) = input::script(text).map_err(|reason| {
        script_error(
            file,
            "@iris",
            reason,
            "Use one // @iris JSON header on the first line.",
        )
    })?;
    let header = parse_and_validate_header(file, raw)?;
    let module = compile_static(file, text)?;
    let has_entry = match &header.contributes {
        Some(Contribution::Commands(_)) => {
            module.has_entry(EntryExport::Activate) || module.has_entry(EntryExport::Run)
        }
        Some(Contribution::Viewers(_)) => module.has_entry(EntryExport::Open),
        None => {
            module.has_entry(EntryExport::Run)
                || module.has_entry(EntryExport::Activate)
                || module.has_entry(EntryExport::Panel)
        }
    };
    if !has_entry {
        return Err(script_error(
            file,
            "entry",
            "missing leading named export",
            "Export activate/run for commands, panel for UI panels, or open for viewers.",
        ));
    }
    Ok((header, module))
}

#[cfg(test)]
pub(super) fn javascript(bytes: &[u8]) -> Result<&'static str, Diagnostic> {
    javascript_checked(SCRIPT, bytes)?;
    Ok("script_declaration")
}

/// Statically determine the minimal V2 capabilities for a script source without executing it.
pub(crate) fn infer_permissions(
    header: Option<&ScriptHeader>,
    js_source: &str,
    module: &CompiledModule,
) -> Vec<Capability> {
    if let Some(explicit) = header.and_then(|h| h.permissions.as_ref()) {
        return explicit.clone();
    }
    let mut caps = BTreeSet::new();
    if js_source.contains("\"bookmark.add\"") || js_source.contains("'bookmark.add'") {
        caps.insert(Capability::Annotations);
    }
    if [
        "playback.toggle",
        "playback.play",
        "playback.pause",
        "playback.seek",
    ]
    .iter()
    .any(|cmd| js_source.contains(&format!("\"{cmd}\"")) || js_source.contains(&format!("'{cmd}'")))
    {
        caps.insert(Capability::ControlPlayback);
    }
    if js_source.contains(".toast(") {
        caps.insert(Capability::Notifications);
    }
    if js_source.contains(".media.get(")
        || js_source.contains(".media.set(")
        || js_source.contains(".media.update(")
    {
        caps.insert(Capability::ReadState);
    }
    if module.has_entry(EntryExport::Panel) {
        caps.insert(Capability::UiSidebar);
    }
    if header.is_some_and(|h| matches!(h.contributes, Some(Contribution::Viewers(_)))) {
        caps.insert(Capability::ReadSelectedResource);
    }
    caps.into_iter().collect()
}

/// Synthesize a canonical V2 `plugin.json` value (`entry: "plugin.js"`, `api_version: "0.0.10"`,
/// `0.0.x` version cap, explicit permissions & commands) accepted by `iris-plugin-host`.
pub(crate) fn synthesize_manifest(
    file: &str,
    header: Option<&ScriptHeader>,
    default_id: &str,
    default_name: &str,
    js_source: &str,
    module: &CompiledModule,
) -> Result<Value, Diagnostic> {
    let id = header.map_or(default_id, |h| h.id.as_str());
    let name = header
        .and_then(|h| h.name.as_deref())
        .unwrap_or_else(|| if header.is_some() { id } else { default_name });
    let version = header.and_then(|h| h.version.as_deref()).unwrap_or("0.0.1");
    let permissions = infer_permissions(header, js_source, module);

    let mut commands = Vec::new();
    let mut viewer_value = None;
    match header.and_then(|h| h.contributes.as_ref()) {
        Some(Contribution::Commands(list)) => {
            for cmd_id in list {
                let title = header
                    .and_then(|h| h.name.as_deref())
                    .filter(|_| list.len() == 1)
                    .unwrap_or(cmd_id.as_str());
                commands.push(json_val!({ "id": cmd_id, "title": title }));
            }
        }
        Some(Contribution::Viewers(list)) => {
            if let Some(first) = list.first() {
                let exts: Vec<String> = first
                    .extensions
                    .iter()
                    .map(|e| e.to_ascii_lowercase())
                    .collect();
                viewer_value = Some(json_val!({
                    "experiment": 1,
                    "extensions": exts,
                }));
            }
        }
        None => {
            if module.has_entry(EntryExport::Activate) || module.has_entry(EntryExport::Run) {
                commands.push(json_val!({ "id": id, "title": name }));
            }
        }
    }

    let mut wire = json_val!({
        "id": id,
        "name": name,
        "version": version,
        "protocol": 2,
        "abi": 2,
        "api_version": PLUGIN_API_VERSION,
        "entry": "plugin.js",
        "permissions": permissions.iter().map(|c| capability_name(*c)).collect::<Vec<_>>(),
    });
    if !commands.is_empty() {
        wire["commands"] = Value::Array(commands);
    }
    if let Some(viewer) = viewer_value {
        wire["viewer"] = viewer;
    }

    // Verify exact V2 manifest compatibility with iris-plugin-host without touching iris-api.
    let mut parsed: Manifest = serde_json::from_value(wire.clone()).map_err(|_| {
        Diagnostic::new(
            file,
            "manifest",
            "IRIS-PLUGIN-001",
            "could not synthesize a valid V2 script manifest",
            "Check the script header id, version, permissions and contributions.",
        )
    })?;
    parsed.entry = Some("plugin.wasm".to_owned());
    parsed.validate_extended().map_err(|reason| {
        Diagnostic::new(
            file,
            "manifest",
            "IRIS-PLUGIN-001",
            reason,
            "Ensure permissions, viewer selectors and commands satisfy V2 manifest rules.",
        )
    })?;
    Ok(wire)
}
