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
use iris_script::Limits as ScriptLimits;
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(crate) const SCRIPT_ENTRY: &str = "plugin.js";
pub(crate) const WASM_ENTRY: &str = "plugin.wasm";
/// Allow bounded leading/trailing whitespace around a 16 KiB SVG before `validate_safe_svg` trims it.
const MAX_SVG_READ_BYTES: usize = MAX_SVG_BYTES + 1024;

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
        "Use check for the Wasm structure. Run the SDK MockHost tests with cargo test --offline --locked --lib --tests.",
    )
}

fn api_err(reason: &'static str, hint: &'static str) -> Diagnostic {
    Diagnostic::new(MANIFEST, "api_version", "IRIS-PLUGIN-002", reason, hint)
}

fn validate(manifest: &Manifest) -> Result<(), Diagnostic> {
    if is_reserved_official_id(&manifest.id) || !is_valid_id(&manifest.id) {
        return Err(contract("id", "invalid or reserved author identifier"));
    }
    if !manifest
        .check_api_compatibility(PLUGIN_API_VERSION)
        .is_compatible()
    {
        return Err(api_err(
            "missing, invalid or incompatible minimum API",
            "Check the published compatibility matrix and use a matching validator.",
        ));
    }
    let supports_viewer = manifest
        .api_version
        .as_deref()
        .and_then(ApiVersion::parse)
        .is_some_and(|v| v.supports(VIEWER_API));
    if manifest.entry.as_deref() == Some(SCRIPT_ENTRY) {
        if !supports_viewer {
            return Err(api_err(
                "script entry plugin.js requires API 0.0.10",
                "Set api_version to 0.0.10 for V2 script packages.",
            ));
        }
        if !matches!(
            ApiVersion::parse(&manifest.version),
            Some(ApiVersion {
                major: 0,
                minor: 0,
                ..
            })
        ) {
            return Err(contract(
                "version",
                "script packages require a strict 0.0.x version",
            ));
        }
    }
    samples::validate_extended_script(manifest).map_err(|reason| {
        if manifest.viewer.is_some() && !supports_viewer {
            return api_err(
                "the experimental viewer requires API 0.0.10",
                "Only opt in if you need the selected-resource viewer experiment.",
            );
        }
        let field = if manifest.protocol != PROTOCOL_VERSION {
            "protocol"
        } else if manifest.abi != ABI_VERSION {
            "abi"
        } else if (manifest.entry.is_some() || manifest.viewer.is_some())
            && !matches!(manifest.entry.as_deref(), Some(WASM_ENTRY | SCRIPT_ENTRY))
        {
            "entry"
        } else if manifest
            .viewer
            .as_ref()
            .is_some_and(|s| s.validate().is_err())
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
/// Static inspection never grants access to a selected resource or a sample.
pub(super) fn mark_viewer(report: &mut Value, wire: &Value) {
    if let Some(viewer) = wire.get("viewer")
        && let Some(obj) = report.as_object_mut()
    {
        for (k, v) in [
            ("experimental", serde_json::json!(true)),
            ("viewer", viewer.clone()),
            ("minimum_api", wire["api_version"].clone()),
            ("permissions", wire["permissions"].clone()),
            ("verification", serde_json::json!("UNVERIFIED")),
            ("publishable", serde_json::json!(false)),
            ("runtime_executed", serde_json::json!(false)),
            ("grants", serde_json::json!([])),
        ] {
            obj.insert(k.to_owned(), v);
        }
    }
}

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

impl<'a> Root<'a> {
    #[inline(always)]
    fn read(self, path: &str, limit: usize) -> Result<Cow<'a, [u8]>, InputError> {
        match self {
            Self::Directory(dir) => input::read_reference(dir, path, limit).map(Cow::Owned),
            Self::Archive(files) => match files.get(path) {
                None => Err(InputError::Unreadable),
                Some(data) if data.len() > limit => Err(InputError::TooLarge),
                Some(data) => Ok(Cow::Borrowed(data.as_slice())),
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

impl<'a> Project<'a> {
    fn read(&mut self, path: &str, field: &str, limit: usize) -> Result<Cow<'a, [u8]>, Diagnostic> {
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
                        display.checked.push((path.clone(), data.into_owned()));
                    }
                }
            }
        }
        Ok(keys)
    }

    fn svg(&mut self, path: &str, field: &str) -> Result<(), Diagnostic> {
        let bytes = self.read(path, field, MAX_SVG_READ_BYTES)?;
        validate_safe_svg(&bytes).map_err(|r| {
            Diagnostic::new(
                path,
                field,
                "IRIS-PLUGIN-004",
                r,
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
                obj.values().try_for_each(|c| self.svg_nodes(c, available))
            }
            Value::Array(items) => items.iter().try_for_each(|c| self.svg_nodes(c, available)),
            _ => Ok(()),
        }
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
            .map_err(|issues| match issues.first() {
                None => contract("view", "invalid workbench view"),
                Some(first) => Diagnostic::new(
                    file,
                    &first.path,
                    first.code,
                    "invalid control, reference or API requirement",
                    "Check the ID, role, label, action and translations at this field.",
                ),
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
            && manifest.workbench.as_ref().is_some_and(|w| w.view == file)
        {
            display.main = Some(wire);
            display.checked.push((file.into(), data.into_owned()));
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
        let mut fonts: BTreeSet<_> = manifest
            .theme
            .iter()
            .flat_map(|t| t.fonts.values())
            .chain(manifest.workbench.iter().flat_map(|w| w.fonts.values()))
            .collect();
        for path in std::mem::take(&mut fonts) {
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
            for path in workbench.icons.values().collect::<BTreeSet<_>>() {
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
    inspect_source(Root::Directory(root), data, mode, None)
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
    let manifest: Manifest = json::typed(MANIFEST, "$", data, &wire).map_err(|mut issue| {
        if let Some(spec) = wire.get("viewer")
            && (!spec.is_object() || serde_json::from_value::<ViewerSpec>(spec.clone()).is_err())
        {
            issue.field = "viewer".into();
        }
        issue
    })?;
    validate(&manifest)?;
    if display.is_some() && manifest.entry.as_deref() == Some(WASM_ENTRY) {
        return Err(preview_entry());
    }
    let (has_wasm, has_script) = (root.has_file(WASM_ENTRY)?, root.has_file(SCRIPT_ENTRY)?);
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
    let scope = match manifest.entry.as_deref() {
        Some(WASM_ENTRY) => {
            if has_script {
                return Err(contract("entry", "undeclared script entry"));
            }
            if mode == Mode::Check {
                let bytes = project.read(WASM_ENTRY, "entry", WASM_LIMIT)?;
                crate::wasm::validate(&bytes).map_err(|reason| {
                    Diagnostic::new(
                        WASM_ENTRY,
                        "entry",
                        "IRIS-PLUGIN-004",
                        reason,
                        "Build a valid Iris V2 WebAssembly module exporting memory and the required ABI functions, importing only iris_v2 host functions.",
                    )
                })?;
                "unpacked_declarations_and_wasm"
            } else {
                "declarations_and_view_references"
            }
        }
        Some(SCRIPT_ENTRY) => {
            if has_wasm {
                return Err(contract("entry", "undeclared Wasm entry"));
            }
            if mode == Mode::Check || has_script {
                let err =
                    |code, reason, hint| Diagnostic::new(SCRIPT_ENTRY, "entry", code, reason, hint);
                let bytes = project.read(
                    SCRIPT_ENTRY,
                    "entry",
                    ScriptLimits::default().max_source_bytes,
                )?;
                let text = std::str::from_utf8(&bytes).map_err(|_| {
                    err(
                        "IRIS-PLUGIN-004",
                        "plugin.js must be valid UTF-8",
                        "Save plugin.js as UTF-8 JavaScript source.",
                    )
                })?;
                let module = samples::compile_static(SCRIPT_ENTRY, text)?;
                samples::validate_script_entries(SCRIPT_ENTRY, &manifest, &module)?;
                if let Some(display) = project.display.as_deref_mut() {
                    display.script_source = Some(text.to_owned());
                    display
                        .checked
                        .push((SCRIPT_ENTRY.to_owned(), bytes.into_owned()));
                }
            }
            if mode == Mode::Check {
                "unpacked_declarations_and_script"
            } else {
                "declarations_and_view_references"
            }
        }
        Some(_) => return Err(contract("entry", "entry must be plugin.wasm or plugin.js")),
        None => {
            if mode == Mode::Check && (has_wasm || has_script) {
                return Err(contract("entry", "undeclared package entry"));
            }
            if mode == Mode::Check {
                "unpacked_declarations_and_wasm"
            } else {
                "declarations_and_view_references"
            }
        }
    };
    Ok((scope, wire))
}

#[cfg(test)]
mod tests {
    use super::{Files, MAX_SVG_BYTES, Mode, inspect_archive, inspect_source};
    use serde_json::json;

    #[test]
    fn accepts_16kib_svg_with_trailing_newline_and_rejects_oversized_trimmed_svg() {
        let manifest = serde_json::to_vec(&json!({
            "id": "demo.svg",
            "name": "SVG",
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": null,
            "workbench": {
                "view": "assets/main.json",
                "icons": { "play": "assets/play.svg" }
            }
        }))
        .unwrap();
        let view = serde_json::to_vec(&json!({
            "kind": "flow",
            "id": "main",
            "direction": "row",
            "children": []
        }))
        .unwrap();
        let prefix = r#"<svg viewBox="0 0 24 24"><path d=""#;
        let suffix = r#""/></svg>"#;
        let fill_len = MAX_SVG_BYTES - prefix.len() - suffix.len();

        // Exact 16,384 bytes trimmed + trailing newline (16,385 raw bytes) matches iris-api/host.
        let exact_with_nl = format!("{prefix}{}{suffix}\n", "M".repeat(fill_len));
        assert_eq!(exact_with_nl.len(), MAX_SVG_BYTES + 1);
        let files = Files::from([
            ("plugin.json".into(), manifest.clone()),
            ("assets/main.json".into(), view.clone()),
            ("assets/play.svg".into(), exact_with_nl.into_bytes()),
        ]);
        inspect_archive(&files, None).expect("16 KiB SVG + trailing newline must pass");

        // Counterexample 1: 16,385 trimmed bytes must fail.
        let over_trimmed = format!("{prefix}{}{suffix}", "M".repeat(fill_len + 1));
        let bad_trimmed = Files::from([
            ("plugin.json".into(), manifest.clone()),
            ("assets/main.json".into(), view.clone()),
            ("assets/play.svg".into(), over_trimmed.into_bytes()),
        ]);
        let err = inspect_archive(&bad_trimmed, None).unwrap_err();
        assert_eq!(err.code, "IRIS-PLUGIN-004");

        // Counterexample 2: 20 KiB SVG fails bounded read.
        let huge = format!("{prefix}{}{suffix}", "M".repeat(20 * 1024));
        let bad_huge = Files::from([
            ("plugin.json".into(), manifest),
            ("assets/main.json".into(), view),
            ("assets/play.svg".into(), huge.into_bytes()),
        ]);
        let err = inspect_archive(&bad_huge, None).unwrap_err();
        assert_eq!(err.code, "IRIS-PLUGIN-004");
    }

    #[test]
    fn accepts_explicit_skip_serializing_if_defaults_in_both_lint_and_check() {
        let manifest = serde_json::to_vec(&json!({
            "id": "demo.defaults",
            "name": "Defaults",
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "permissions": ["ui_dock_panel"],
            "subscribe_events": ["dock_panel"],
            "dock_panels": [{"id": "notes", "title": "Notes", "speech": null}],
            "dependencies": [],
            "delivery_contracts": [],
            "viewport_gestures": {}
        }))
        .unwrap();
        let files = Files::from([
            ("plugin.json".into(), manifest.clone()),
            ("plugin.wasm".into(), crate::wasm::minimal_v2_module()),
        ]);
        inspect_source(super::Root::Archive(&files), &manifest, Mode::Lint, None)
            .expect("lint accepts explicit skip_serializing_if defaults");
        inspect_archive(&files, None).expect("check accepts explicit skip_serializing_if defaults");

        // Explicit null viewer remains rejected with field == "viewer".
        let bad_viewer = serde_json::to_vec(&json!({
            "id": "demo.defaults",
            "name": "Defaults",
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "viewer": null
        }))
        .unwrap();
        let bad_files = Files::from([
            ("plugin.json".into(), bad_viewer),
            ("plugin.wasm".into(), crate::wasm::minimal_v2_module()),
        ]);
        let err = inspect_archive(&bad_files, None).unwrap_err();
        assert_eq!(err.field, "viewer");
    }
}
