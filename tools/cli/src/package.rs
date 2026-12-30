//! Link declarations to local files using the published iris-api validators.
//! Supports declarative (`entry: null`), Wasm (`entry: "plugin.wasm"`), and
//! script (`entry: "plugin.js"`) V2 packages with zero execution.
use super::{
    Diagnostic, MANIFEST, Mode, PLUGIN_API_VERSION,
    input::{self, InputError},
    json, samples,
};
use iris_api::{
    ApiVersion, ComponentContract, ENTRY_LIMIT, EXPANDED_LIMIT, LOCALE_JSON_LIMIT, LocaleCatalog,
    MAX_FONT_BYTES, MAX_SVG_BYTES, PROTOCOL_VERSION, VIEW_JSON_LIMIT, VIEWER_API, WASM_LIMIT,
    WorkbenchRole, WorkbenchValidationContext, WorkbenchViewDoc, is_reserved_official_id,
    is_valid_id,
    v2::{ABI_VERSION, Capability, Manifest, ViewerSpec},
    validate_package_path, validate_safe_svg, validate_sfnt_font,
};
use iris_script::{EntryExport, Limits as ScriptLimits};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(crate) const SCRIPT_ENTRY: &str = "plugin.js";
pub(crate) const WASM_ENTRY: &str = "plugin.wasm";

fn contract(field: &str, reason: &'static str) -> Diagnostic {
    Diagnostic::new(
        MANIFEST,
        field,
        "IRIS-PLUGIN-001",
        reason,
        "Check the declaration and permissions against the selected plugin API.",
    )
}

pub(super) fn preview_entry() -> Diagnostic {
    Diagnostic::new(
        MANIFEST,
        "entry",
        "IRIS-PLUGIN-001",
        "preview cannot execute Wasm entries",
        "Use check to inspect the declared Wasm entry without executing it.",
    )
}

fn validate(manifest: &Manifest) -> Result<(), Diagnostic> {
    if is_reserved_official_id(&manifest.id) || !is_valid_id(&manifest.id) {
        return Err(contract("id", "invalid or reserved author identifier"));
    }
    if !manifest
        .check_api_compatibility(PLUGIN_API_VERSION)
        .is_compatible()
    {
        return Err(Diagnostic::new(
            MANIFEST,
            "api_version",
            "IRIS-PLUGIN-002",
            "missing, invalid or incompatible minimum API",
            "Check the published compatibility matrix and use a matching validator.",
        ));
    }
    let is_script = manifest.entry.as_deref() == Some(SCRIPT_ENTRY);
    if is_script {
        if !manifest
            .api_version
            .as_deref()
            .and_then(ApiVersion::parse)
            .is_some_and(|version| version.supports(VIEWER_API))
        {
            return Err(Diagnostic::new(
                MANIFEST,
                "api_version",
                "IRIS-PLUGIN-002",
                "script entry plugin.js requires API 0.0.10",
                "Set api_version to 0.0.10 for V2 script packages.",
            ));
        }
        let Some(ApiVersion {
            major: 0, minor: 0, ..
        }) = ApiVersion::parse(&manifest.version)
        else {
            return Err(Diagnostic::new(
                MANIFEST,
                "version",
                "IRIS-PLUGIN-001",
                "script packages require a strict 0.0.x version",
                "Use a 0.0.x version such as 0.0.1.",
            ));
        };
    }
    let mut check_manifest = manifest.clone();
    if is_script {
        check_manifest.entry = Some(WASM_ENTRY.to_owned());
    }
    check_manifest.validate_extended().map_err(|reason| {
        let field = if manifest.protocol != PROTOCOL_VERSION {
            "protocol"
        } else if manifest.abi != ABI_VERSION {
            "abi"
        } else if (manifest.entry.is_some() || manifest.viewer.is_some())
            && !matches!(manifest.entry.as_deref(), Some(WASM_ENTRY | SCRIPT_ENTRY))
        {
            "entry"
        } else if manifest.viewer.is_some()
            && manifest
                .api_version
                .as_deref()
                .and_then(ApiVersion::parse)
                .is_none_or(|version| !version.supports(VIEWER_API))
        {
            return Diagnostic::new(
                MANIFEST,
                "api_version",
                "IRIS-PLUGIN-002",
                "the experimental viewer requires API 0.0.10",
                "Only opt in if you need the selected-resource viewer experiment.",
            );
        } else if manifest
            .viewer
            .as_ref()
            .is_some_and(|spec| spec.validate().is_err())
        {
            "viewer"
        } else if manifest
            .workbench
            .as_ref()
            .is_some_and(|v| v.validate().is_err())
        {
            "workbench"
        } else if manifest
            .locales
            .as_ref()
            .is_some_and(|v| v.validate().is_err())
        {
            "locales"
        } else if manifest
            .permissions
            .contains(&Capability::ReadSelectedResource)
            != manifest.viewer.is_some()
            || manifest.permissions.iter().collect::<BTreeSet<_>>().len()
                != manifest.permissions.len()
        {
            "permissions"
        } else {
            "$"
        };
        contract(field, reason)
    })
}

/// Surface exactly the reviewed selectors, including explicit empty defaults.
/// A declaration describes a request. The CLI never opens a selected resource.
pub(super) fn mark_viewer(report: &mut Value, wire: &Value) {
    if let Some(viewer) = wire.get("viewer") {
        report["experimental"] = serde_json::json!(true);
        report["viewer"] = viewer.clone();
        report["minimum_api"] = wire["api_version"].clone();
        report["permissions"] = wire["permissions"].clone();
        report["verification"] = serde_json::json!("UNVERIFIED");
        report["publishable"] = serde_json::json!(false);
        report["runtime_executed"] = serde_json::json!(false);
        report["grants"] = serde_json::json!([]);
    }
}

/// The terminal preview / sandboxed runner only consumes documents that passed
/// the regular validators. Do not independently resolve or parse displayed assets.
#[derive(Default)]
pub(super) struct Display {
    pub main: Option<Value>,
    pub messages: BTreeMap<String, String>,
    pub checked: Vec<(String, Vec<u8>)>,
    pub script_source: Option<String>,
}

pub(super) type Files = BTreeMap<String, Vec<u8>>;

#[derive(Clone, Copy)]
enum Root<'a> {
    Directory(&'a Path),
    Archive(&'a Files),
}

impl Root<'_> {
    fn read(self, path: &str, limit: usize) -> Result<Vec<u8>, InputError> {
        match self {
            Self::Directory(dir) => input::read(&input::reference(dir, path)?, limit),
            Self::Archive(files) => match files.get(path) {
                None => Err(InputError::Unreadable),
                Some(data) if data.len() > limit => Err(InputError::TooLarge),
                Some(data) => Ok(data.clone()),
            },
        }
    }

    fn has_file(self, name: &str) -> Result<bool, Diagnostic> {
        match self {
            Self::Archive(files) => Ok(files.contains_key(name)),
            Self::Directory(dir) => match dir.join(name).symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(_) => Err(Diagnostic::input(MANIFEST, "entry", InputError::Unreadable)),
                Ok(_) => Ok(true),
            },
        }
    }
}

struct Project<'a> {
    root: Root<'a>,
    remaining: usize,
    reads: usize,
    display: Option<&'a mut Display>,
    regions: BTreeSet<String>,
}

impl Project<'_> {
    fn read(&mut self, path: &str, field: &str, limit: usize) -> Result<Vec<u8>, Diagnostic> {
        validate_package_path(path).map_err(|why| contract(field, why))?;
        self.reads += 1;
        if self.reads > ENTRY_LIMIT {
            return Err(contract(field, "too many referenced files"));
        }
        let data = self
            .root
            .read(path, limit.min(self.remaining))
            .map_err(|e| Diagnostic::input(path, field, e))?;
        self.remaining -= data.len();
        Ok(data)
    }

    fn locales(&mut self, manifest: &Manifest) -> Result<BTreeSet<String>, Diagnostic> {
        let mut keys = BTreeSet::new();
        if let Some(locales) = &manifest.locales {
            for (locale, path) in &locales.files {
                let data = self.read(path, "locales.files", LOCALE_JSON_LIMIT)?;
                let wire = json::parse(path, &data)?;
                let catalog: LocaleCatalog = json::typed(path, "messages", &data, &wire)?;
                catalog.validate().map_err(|reason| {
                    Diagnostic::new(
                        path,
                        "messages",
                        "IRIS-UI-003",
                        reason,
                        "Check each locale key and its translated text.",
                    )
                })?;
                if locale == &locales.default_locale {
                    keys = catalog.key_set();
                    if let Some(display) = self.display.as_deref_mut() {
                        display.messages = catalog.messages;
                        display.checked.push((path.clone(), data));
                    }
                }
            }
        }
        Ok(keys)
    }

    fn svg(&mut self, path: &str, field: &str) -> Result<(), Diagnostic> {
        let bytes = self.read(path, field, MAX_SVG_BYTES)?;
        validate_safe_svg(&bytes).map_err(|reason| {
            Diagnostic::new(
                path,
                field,
                "IRIS-PLUGIN-004",
                reason,
                "Use a supported static SVG.",
            )
        })
    }

    fn svg_nodes(
        &mut self,
        wire: &Value,
        available: &mut BTreeSet<String>,
    ) -> Result<(), Diagnostic> {
        match wire {
            Value::Object(obj) => {
                if obj.get("kind").and_then(Value::as_str) == Some("svg_decor")
                    && let Some(path) = obj.get("asset").and_then(Value::as_str)
                    && available.insert(path.to_owned())
                {
                    if !iris_api::is_safe_asset_path(path, ".svg") {
                        return Err(contract("asset", "invalid packaged SVG path"));
                    }
                    self.svg(path, "asset")?;
                }
                for child in obj.values() {
                    self.svg_nodes(child, available)?;
                }
            }
            Value::Array(items) => {
                for child in items {
                    self.svg_nodes(child, available)?;
                }
            }
            _ => (),
        }
        Ok(())
    }

    fn view(
        &mut self,
        file: &str,
        context: &mut WorkbenchValidationContext,
        manifest: &Manifest,
        components: &mut ComponentContract,
    ) -> Result<(), Diagnostic> {
        let data = self.read(file, "view", VIEW_JSON_LIMIT)?;
        let wire = json::parse(file, &data)?;
        let doc: WorkbenchViewDoc = json::typed(file, "root", &data, &wire)?;
        self.svg_nodes(&wire, context.available_assets.get_or_insert_default())?;
        let scope = doc
            .validate_for_api(file, context, manifest.api_version.as_deref())
            .map_err(|issues| {
                let Some(first) = issues.first() else {
                    return contract("view", "invalid workbench view");
                };
                Diagnostic::new(
                    file,
                    &first.path,
                    first.code,
                    "invalid control, reference or API requirement",
                    "Check the ID, role, label, action and translations at this field.",
                )
            })?;
        if scope.has_content_panel && !manifest.has_content_api() {
            return Err(Diagnostic::new(
                file,
                "root",
                "IRIS-PLUGIN-002",
                "unsupported content panel",
                "Check the declared minimum API against the capabilities used by this view.",
            ));
        }
        if !self.regions.is_disjoint(&scope.region_ids) {
            return Err(contract("view", "duplicate region across package views"));
        }
        self.regions.extend(scope.region_ids);
        components.merge(&scope.component, file).map_err(|err| {
            Diagnostic::new(
                file,
                &err.path,
                err.code,
                "inconsistent component signature",
                "Use one field type and command signature across contributions.",
            )
        })?;
        if let Some(display) = self.display.as_deref_mut()
            && manifest
                .workbench
                .as_ref()
                .is_some_and(|workbench| workbench.view == file)
        {
            display.main = Some(wire);
            display.checked.push((file.into(), data));
        }
        Ok(())
    }

    fn assets(&mut self, manifest: &Manifest) -> Result<(), Diagnostic> {
        let mut ctx = WorkbenchValidationContext {
            source_ids: manifest.sources.iter().map(|s| s.id.clone()).collect(),
            default_locale_keys: Some(self.locales(manifest)?),
            ..Default::default()
        };
        let mut components = ComponentContract::default();
        let fonts = manifest
            .theme
            .iter()
            .flat_map(|theme| theme.fonts.values())
            .chain(
                manifest
                    .workbench
                    .iter()
                    .flat_map(|spec| spec.fonts.values()),
            );
        for path in fonts.collect::<BTreeSet<_>>() {
            let data = self.read(path, "fonts", MAX_FONT_BYTES)?;
            validate_sfnt_font(&data).map_err(|reason| {
                Diagnostic::new(
                    path,
                    "fonts",
                    "IRIS-PLUGIN-004",
                    reason,
                    "Use a supported local font asset.",
                )
            })?;
        }
        if let Some(workbench) = &manifest.workbench {
            for path in workbench.icons.values() {
                self.svg(path, "workbench.icons")?;
            }
            ctx.auxiliary_ids = workbench.auxiliary_id_set();
            self.view(&workbench.view, &mut ctx, manifest, &mut components)?;
            ctx.role = WorkbenchRole::Auxiliary;
            for aux in &workbench.auxiliary {
                self.view(&aux.view, &mut ctx, manifest, &mut components)?;
            }
        }
        ctx.auxiliary_ids.clear();
        ctx.role = manifest.component_role();
        for slot in &manifest.component_slots {
            self.view(&slot.view, &mut ctx, manifest, &mut components)?;
        }
        Ok(())
    }
}

pub(super) fn inspect(
    root: &Path,
    data: &[u8],
    mode: Mode,
) -> Result<(&'static str, Value), Diagnostic> {
    inspect_with_display(root, data, mode, None)
}

pub(super) fn inspect_with_display(
    root: &Path,
    data: &[u8],
    mode: Mode,
    display: Option<&mut Display>,
) -> Result<(&'static str, Value), Diagnostic> {
    inspect_source(Root::Directory(root), data, mode, display)
}

pub(super) fn inspect_archive(
    files: &Files,
    display: Option<&mut Display>,
) -> Result<Value, Diagnostic> {
    let manifest = files
        .get(MANIFEST)
        .ok_or_else(|| contract("$", "missing plugin.json"))?;
    inspect_source(Root::Archive(files), manifest, Mode::Check, display).map(|(_, wire)| wire)
}

// Only on a failed exact decode, distinguish a recognized but omitted
// declaration from a typo. Derive the field from the installed API, so an
// ordinary empty permissions list is never mistaken for an omitted key.
fn omitted_field<'a>(data: &[u8], wire: &'a Value) -> Option<&'a str> {
    let manifest: Manifest = serde_json::from_slice(data).ok()?;
    let normalized = serde_json::to_value(manifest).ok()?;
    wire.as_object()?
        .keys()
        .find(|key| normalized.get(key.as_str()).is_none())
        .map(String::as_str)
}

fn inspect_source(
    root: Root<'_>,
    data: &[u8],
    mode: Mode,
    display: Option<&mut Display>,
) -> Result<(&'static str, Value), Diagnostic> {
    let wire = json::parse(MANIFEST, data)?;
    if matches!(root, Root::Directory(_))
        && (wire.get("layout").is_some() || wire.get("button").is_some())
    {
        return Ok((samples::workspace(data, &wire)?, wire));
    }
    // Lint permits drafts with empty root collections. Check, pack and ZIP
    // readback must retain every key, just like SDK validate-manifest.
    let draft = (mode == Mode::Lint).then(|| {
        let mut draft = wire.clone();
        if let Some(root) = draft.as_object_mut() {
            root.retain(|_, v| {
                !v.as_array().is_some_and(Vec::is_empty)
                    && !v.as_object().is_some_and(serde_json::Map::is_empty)
            });
        }
        draft
    });
    let manifest: Manifest = json::typed(MANIFEST, "$", data, draft.as_ref().unwrap_or(&wire))
        .map_err(|mut issue| {
            if let Some(spec) = wire.get("viewer")
                && (!spec.is_object()
                    || serde_json::from_value::<ViewerSpec>(spec.clone()).is_err())
            {
                issue.field = "viewer".into();
            } else if mode == Mode::Check
                && let Some(key) = omitted_field(data, &wire)
            {
                issue.field = key.into();
                issue.reason = "empty declaration omitted by the SDK";
                issue.hint = "Remove this optional key when it has no entries, then check again.";
            }
            issue
        })?;
    validate(&manifest)?;
    if display.is_some() && manifest.entry.as_deref() == Some(WASM_ENTRY) {
        return Err(preview_entry());
    }
    let has_wasm = root.has_file(WASM_ENTRY)?;
    let has_script = root.has_file(SCRIPT_ENTRY)?;
    if has_wasm && has_script {
        return Err(contract(
            "entry",
            "package cannot contain both plugin.wasm and plugin.js",
        ));
    }
    let mut project = Project {
        root,
        remaining: EXPANDED_LIMIT.saturating_sub(data.len()),
        reads: 1,
        display,
        regions: BTreeSet::new(),
    };
    project.assets(&manifest)?;
    match manifest.entry.as_deref() {
        Some(WASM_ENTRY) => {
            if has_script {
                return Err(contract("entry", "undeclared script entry"));
            }
            if mode == Mode::Check {
                let bytes = project.read(WASM_ENTRY, "entry", WASM_LIMIT)?;
                if let Err(reason) = crate::wasm::validate(&bytes) {
                    return Err(Diagnostic::new(
                        WASM_ENTRY,
                        "entry",
                        "IRIS-PLUGIN-004",
                        reason,
                        "Build a valid Iris V2 WebAssembly module exporting memory and the required ABI functions, importing only iris_v2 host functions.",
                    ));
                }
                Ok(("unpacked_declarations_and_wasm", wire))
            } else {
                Ok(("declarations_and_view_references", wire))
            }
        }
        Some(SCRIPT_ENTRY) => {
            if has_wasm {
                return Err(contract("entry", "undeclared Wasm entry"));
            }
            if mode == Mode::Check || has_script {
                let bytes = project.read(
                    SCRIPT_ENTRY,
                    "entry",
                    ScriptLimits::default().max_source_bytes,
                )?;
                let text = std::str::from_utf8(&bytes).map_err(|_| {
                    Diagnostic::new(
                        SCRIPT_ENTRY,
                        "entry",
                        "IRIS-PLUGIN-004",
                        "plugin.js must be valid UTF-8",
                        "Save plugin.js as UTF-8 JavaScript source.",
                    )
                })?;
                let module = samples::compile_static(SCRIPT_ENTRY, text)?;
                if module.entry_exports().is_empty() {
                    return Err(Diagnostic::new(
                        SCRIPT_ENTRY,
                        "entry",
                        "IRIS-PLUGIN-001",
                        "script module exports no recognized Iris entry",
                        "Export at least one of activate, run, panel or open from plugin.js.",
                    ));
                }
                if manifest.viewer.is_some() && !module.has_entry(EntryExport::Open) {
                    return Err(Diagnostic::new(
                        SCRIPT_ENTRY,
                        "entry",
                        "IRIS-PLUGIN-001",
                        "viewer script must export an open(view) function",
                        "Export open(view) in plugin.js for viewer packages.",
                    ));
                }
                if let Some(display) = project.display.as_deref_mut() {
                    display.script_source = Some(text.to_owned());
                    display.checked.push((SCRIPT_ENTRY.to_owned(), bytes));
                }
            }
            if mode == Mode::Check {
                Ok(("unpacked_declarations_and_script", wire))
            } else {
                Ok(("declarations_and_view_references", wire))
            }
        }
        Some(_) => Err(contract("entry", "entry must be plugin.wasm or plugin.js")),
        None => {
            if mode == Mode::Check && (has_wasm || has_script) {
                return Err(contract("entry", "undeclared package entry"));
            }
            if mode == Mode::Check {
                Ok(("unpacked_declarations_and_wasm", wire))
            } else {
                Ok(("declarations_and_view_references", wire))
            }
        }
    }
}
