//! Canonical standalone plugin package validator (zero `libmpv`, zero `gpui`).
//!
//! Validates an unpacked plugin directory with the exact `iris-api` contracts the host
//! loader uses: strict exact JSON decoding (duplicate keys, nesting, unknown keys),
//! `Manifest::validate`, compatible `api_version`, Wasm entry magic, declarative workbench
//! views (`WorkbenchViewDoc::validate_for_api`), auxiliary views, component slot views, packaged
//! locale catalogs, and safe static SVG assets.
//!
//! ```text
//! cargo run --locked --offline -p iris-plugin-sdk --example validate-manifest -- --dir <plugin-dir>
//! ```
//!
//! Prints one JSON report on stdout and exits `0` (valid), `1` (rejected), or `2` (usage).

#[path = "validate-manifest/decode.rs"]
mod decode;
#[path = "validate-manifest/hints.rs"]
mod hints;
#[path = "validate-manifest/package_fs.rs"]
mod package_fs;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use iris_plugin_sdk::api::{
    ApiCompatibility, EXPANDED_LIMIT, LOCALE_JSON_LIMIT, LocaleCatalog, MAX_FONT_BYTES,
    MAX_SVG_BYTES, PLUGIN_API_VERSION, VIEW_JSON_LIMIT, WASM_LIMIT, WorkbenchDiagnostic,
    WorkbenchValidationContext, WorkbenchViewDoc, check_api_compatibility, is_reserved_official_id,
    is_safe_asset_path, is_safe_font_asset_path, v2::Manifest, validate_safe_svg,
    validate_sfnt_font,
};
use serde_json::{Value, json};

use decode::{decode_exact, report_decode_error};
use hints::{Report, ScopeUnion, manifest_field, manifest_hint, resolve_object_id, view_hint};
use package_fs::{
    EXPANDED_MAX_BYTES, PackageBudget, ReadFileError, collect_assets, read_package_file,
};

const MANIFEST_LIMIT: usize = iris_plugin_sdk::api::v2::MESSAGE_LIMIT;
const VIEW_LIMIT: usize = VIEW_JSON_LIMIT;
const LOCALE_LIMIT: usize = LOCALE_JSON_LIMIT;
const WASM_MAX_BYTES: u64 = WASM_LIMIT as u64;
const SCRIPT_MAX_BYTES: u64 = 1024 * 1024;
const SVG_READ_LIMIT: u64 = (MAX_SVG_BYTES + 1024) as u64;
const WASM_HEADER: &[u8; 8] = b"\0asm\x01\0\0\0";
const WASM_ENTRY: &str = "plugin.wasm";
const SCRIPT_ENTRY: &str = "plugin.js";

struct Validator<'a> {
    root: &'a Path,
    api_version: Option<&'a str>,
    report: Report,
    assets: BTreeSet<String>,
    default_locale_keys: BTreeSet<String>,
    components: iris_plugin_sdk::api::ComponentContract,
    scope: ScopeUnion,
}

impl Validator<'_> {
    fn check_svg_asset(
        &mut self,
        owner_file: &str,
        object_id: Option<String>,
        field: &str,
        path: &str,
    ) {
        if !is_safe_asset_path(path, ".svg") {
            self.report.push(
                owner_file,
                object_id,
                field,
                "unsafe_svg_asset",
                format!("`{path}` is not a safe assets/*.svg path"),
                "reference an SVG under assets/ without `..`, backslashes, or reserved names",
            );
            return;
        }
        match read_package_file(self.root, path, SVG_READ_LIMIT) {
            Err(ReadFileError::TooLarge(reason)) => self.report.push(
                path,
                object_id,
                field,
                "too_large",
                reason,
                "keep SVG assets compact and within 16 KiB",
            ),
            Err(ReadFileError::Other(reason)) => self.report.push(
                owner_file,
                object_id,
                field,
                "missing_svg_asset",
                reason,
                "package the SVG file at exactly this path",
            ),
            Ok(bytes) => {
                if let Err(reason) = validate_safe_svg(&bytes) {
                    if std::str::from_utf8(&bytes).is_ok_and(|s| s.trim().len() > MAX_SVG_BYTES) {
                        self.report.push(
                            path,
                            object_id,
                            field,
                            "too_large",
                            format!("`{path}` exceeds {MAX_SVG_BYTES} bytes"),
                            "keep SVG assets compact and within 16 KiB",
                        );
                    } else {
                        self.report.push(
                            path,
                            object_id,
                            field,
                            "unsafe_svg",
                            reason,
                            "use static vector shapes only: no scripts, styles, entities, links, or embedded images, and size in 1..=1024px (aspect <= 64:1)",
                        );
                    }
                }
            }
        }
    }

    fn check_font_asset(&mut self, owner_file: &str, slot: &str, field: &str, path: &str) {
        if !is_safe_font_asset_path(path) {
            self.report.push(
                owner_file,
                Some(slot.to_owned()),
                field,
                "unsafe_font_asset",
                format!("`{path}` is not a safe assets/*.ttf or assets/*.otf path"),
                "reference a raw TTF/OTF font under assets/ without `..`, backslashes, or reserved names",
            );
            return;
        }
        match read_package_file(self.root, path, MAX_FONT_BYTES as u64) {
            Err(ReadFileError::TooLarge(reason)) => self.report.push(
                path,
                Some(slot.to_owned()),
                field,
                "too_large",
                reason,
                "keep each bundled TTF/OTF font within 4 MiB",
            ),
            Err(ReadFileError::Other(reason)) => self.report.push(
                owner_file,
                Some(slot.to_owned()),
                field,
                "missing_font_asset",
                reason,
                "package the font file at exactly this path",
            ),
            Ok(bytes) => {
                if let Err(reason) = validate_sfnt_font(&bytes) {
                    self.report.push(
                        path,
                        Some(slot.to_owned()),
                        field,
                        "invalid_font_asset",
                        reason,
                        "bundle a single-face TrueType (.ttf) or OpenType CFF (.otf) font with valid table checksums and no TTC/WOFF/SVG tables",
                    );
                }
            }
        }
    }

    fn validate_theme_fonts(&mut self, manifest: &Manifest) {
        let Some(theme) = &manifest.theme else {
            return;
        };
        for (slot, path) in &theme.fonts {
            self.check_font_asset("plugin.json", slot, "theme.fonts", path);
        }
    }

    fn validate_locales(&mut self, manifest: &Manifest) {
        let Some(locales) = &manifest.locales else {
            return;
        };
        for (tag, path) in &locales.files {
            if !is_safe_asset_path(path, ".json") {
                continue;
            }
            let bytes = match read_package_file(self.root, path, LOCALE_LIMIT as u64) {
                Ok(bytes) => bytes,
                Err(ReadFileError::TooLarge(reason)) => {
                    self.report.push(
                        path,
                        Some(tag.clone()),
                        "locales.files",
                        "too_large",
                        reason,
                        "keep each locale catalog JSON within 64 KiB",
                    );
                    continue;
                }
                Err(ReadFileError::Other(reason)) => {
                    self.report.push(
                        path,
                        Some(tag.clone()),
                        "locales.files",
                        "missing_locale",
                        reason,
                        "package the declared locale catalog at exactly this path",
                    );
                    continue;
                }
            };
            match decode_exact::<LocaleCatalog>(&bytes, LOCALE_LIMIT) {
                Err(err) => report_decode_error(&mut self.report, path, err),
                Ok((catalog, _)) => {
                    if let Err(message) = catalog.validate() {
                        self.report.push(
                            path,
                            Some(tag.clone()),
                            "messages",
                            "locale",
                            message,
                            "use valid ids as keys and single-paragraph values up to 1024 bytes",
                        );
                    }
                    if *tag == locales.default_locale {
                        self.default_locale_keys = catalog.key_set();
                    }
                }
            }
        }
    }

    fn validate_view(&mut self, file: &str, ctx: &WorkbenchValidationContext) {
        if !is_safe_asset_path(file, ".json") {
            // Manifest::validate already reported the unsafe declaration.
            return;
        }
        let bytes = match read_package_file(self.root, file, VIEW_LIMIT as u64) {
            Ok(bytes) => bytes,
            Err(ReadFileError::TooLarge(reason)) => {
                self.report.push_file(
                    file,
                    "too_large",
                    reason,
                    "split or simplify the workbench view JSON so it stays within 64 KiB",
                );
                return;
            }
            Err(ReadFileError::Other(reason)) => {
                self.report.push_file(
                    file,
                    "missing_view",
                    reason,
                    "package the declared view JSON at exactly this path",
                );
                return;
            }
        };
        let (doc, wire) = match decode_exact::<WorkbenchViewDoc>(&bytes, VIEW_LIMIT) {
            Ok(decoded) => decoded,
            Err(err) => {
                report_decode_error(&mut self.report, file, err);
                return;
            }
        };
        let mut decor_assets = BTreeSet::new();
        collect_svg_decor_assets(&wire, &mut decor_assets);
        for (asset, object_id) in decor_assets {
            if self.assets.contains(&asset) {
                self.check_svg_asset(file, object_id, "asset", &asset);
            }
        }
        match doc.validate_for_api(file, ctx, self.api_version) {
            Ok(scope) => {
                if let Err(e) = self.components.merge(&scope.component, file) {
                    self.report
                        .push(file, None, &e.path, e.code, e.message, view_hint(e.code));
                }
                self.scope.add(file, &scope, &mut self.report);
            }
            Err(diagnostics) => {
                for WorkbenchDiagnostic {
                    file,
                    path,
                    code,
                    message,
                } in diagnostics
                {
                    self.report.push(
                        &file,
                        resolve_object_id(&wire, &path),
                        &path,
                        code,
                        message,
                        view_hint(code),
                    );
                }
            }
        }
    }

    fn validate_workbench(&mut self, manifest: &Manifest) {
        let Some(workbench) = &manifest.workbench else {
            return;
        };
        for (icon_id, path) in &workbench.icons {
            self.check_svg_asset(
                "plugin.json",
                Some(icon_id.clone()),
                "workbench.icons",
                path,
            );
        }
        for (slot, path) in &workbench.fonts {
            self.check_font_asset("plugin.json", slot, "workbench.fonts", path);
        }
        let base = WorkbenchValidationContext {
            source_ids: manifest.sources.iter().map(|s| s.id.clone()).collect(),
            role: iris_plugin_sdk::api::WorkbenchRole::Main,
            auxiliary_ids: workbench.auxiliary_id_set(),
            available_assets: Some(self.assets.clone()),
            default_locale_keys: Some(self.default_locale_keys.clone()),
        };
        self.validate_view(&workbench.view, &base);
        if self.scope.has_content_panel && !manifest.has_content_api() {
            self.report.push(
                &workbench.view,
                None,
                "root",
                "content_panel_api",
                "content_panel requires API 0.1.3",
                "set api_version to 0.1.3 or later in plugin.json",
            );
        }
        let aux_ctx = WorkbenchValidationContext {
            role: iris_plugin_sdk::api::WorkbenchRole::Auxiliary,
            ..base
        };
        for aux in &workbench.auxiliary {
            self.validate_view(&aux.view, &aux_ctx);
        }
    }

    fn validate_component_slots(&mut self, manifest: &Manifest) {
        if manifest.component_slots.is_empty() {
            return;
        }
        let slot_ctx = WorkbenchValidationContext {
            source_ids: manifest.sources.iter().map(|s| s.id.clone()).collect(),
            role: manifest.component_role(),
            auxiliary_ids: BTreeSet::new(),
            available_assets: Some(self.assets.clone()),
            default_locale_keys: Some(self.default_locale_keys.clone()),
        };
        for slot in &manifest.component_slots {
            self.validate_view(&slot.view, &slot_ctx);
        }
    }
}

fn collect_svg_decor_assets(value: &Value, out: &mut BTreeSet<(String, Option<String>)>) {
    match value {
        Value::Object(map) => {
            if map.get("kind").and_then(Value::as_str) == Some("svg_decor")
                && let Some(asset) = map.get("asset").and_then(Value::as_str)
            {
                let id = map.get("id").and_then(Value::as_str).map(str::to_owned);
                out.insert((asset.to_owned(), id));
            }
            map.values().for_each(|v| collect_svg_decor_assets(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| collect_svg_decor_assets(v, out)),
        _ => {}
    }
}

fn validate_manifest_contract(
    manifest: &Manifest,
    plugin_id: &Option<String>,
    allow_official: bool,
    report: &mut Report,
) {
    if !allow_official && is_reserved_official_id(&manifest.id) {
        report.push(
            "plugin.json",
            plugin_id.clone(),
            "id",
            "reserved_plugin_id",
            format!(
                "plugin id `{}` uses reserved official namespace `iris.*`",
                manifest.id
            ),
            "choose a non-iris namespace such as vendor.my-plugin (pass --allow-official for bundled official plugins)",
        );
    }
    match check_api_compatibility(manifest.api_version.as_deref(), PLUGIN_API_VERSION) {
        ApiCompatibility::Compatible => {}
        other => report.push(
            "plugin.json",
            plugin_id.clone(),
            "api_version",
            "api_version",
            format!(
                "api_version {:?} is not compatible with Plugin API {PLUGIN_API_VERSION} ({other:?})",
                manifest.api_version
            ),
            format!("declare \"api_version\": \"{PLUGIN_API_VERSION}\""),
        ),
    }
    if let Err(message) = manifest.validate_extended() {
        let field = manifest_field(message);
        report.push(
            "plugin.json",
            plugin_id.clone(),
            field,
            "manifest",
            message,
            manifest_hint(field),
        );
    }
}

fn account_entry_bytes(
    entry: &str,
    len: usize,
    plugin_id: &Option<String>,
    budget: &mut PackageBudget<'_>,
    report: &mut Report,
) {
    *budget.entry_count = budget.entry_count.saturating_add(1);
    budget.seen_lower.insert(entry.to_ascii_lowercase());
    *budget.total_bytes = budget.total_bytes.saturating_add(len as u64);
    if *budget.total_bytes > EXPANDED_MAX_BYTES {
        report.push(
            entry,
            plugin_id.clone(),
            "entry",
            "package_too_large",
            format!("expanded package size exceeds {EXPANDED_LIMIT} bytes (64 MiB)"),
            "shrink the entry module or assets so total package size stays within 64 MiB",
        );
    }
}

fn validate_entry(
    root: &Path,
    manifest: &Manifest,
    plugin_id: &Option<String>,
    budget: &mut PackageBudget<'_>,
    report: &mut Report,
) {
    let has_wasm = std::fs::symlink_metadata(root.join(WASM_ENTRY)).is_ok();
    let has_script = std::fs::symlink_metadata(root.join(SCRIPT_ENTRY)).is_ok();
    match manifest.entry.as_deref() {
        Some(WASM_ENTRY) => {
            if has_script {
                report.push(
                    SCRIPT_ENTRY,
                    plugin_id.clone(),
                    "entry",
                    "stray_script",
                    "Wasm plugin (entry: \"plugin.wasm\") must not contain plugin.js",
                    "remove plugin.js or switch entry to \"plugin.js\"",
                );
            }
            match read_package_file(root, WASM_ENTRY, WASM_MAX_BYTES) {
                Err(ReadFileError::TooLarge(reason)) => report.push(
                    WASM_ENTRY,
                    plugin_id.clone(),
                    "entry",
                    "too_large",
                    reason,
                    "optimize and strip plugin.wasm so it stays within 16 MiB",
                ),
                Err(ReadFileError::Other(reason)) => report.push(
                    WASM_ENTRY,
                    plugin_id.clone(),
                    "entry",
                    "missing_entry",
                    reason,
                    "build the guest to wasm32-unknown-unknown and place it at plugin.wasm",
                ),
                Ok(bytes) => {
                    account_entry_bytes(WASM_ENTRY, bytes.len(), plugin_id, budget, report);
                    if !bytes.starts_with(WASM_HEADER) {
                        report.push(
                            WASM_ENTRY,
                            plugin_id.clone(),
                            "entry",
                            "wasm_magic",
                            "entry does not start with the Wasm v1 header `\\0asm`",
                            "package the compiled .wasm module, not source or text",
                        );
                    }
                }
            }
        }
        Some(SCRIPT_ENTRY) => {
            if has_wasm {
                report.push(
                    WASM_ENTRY,
                    plugin_id.clone(),
                    "entry",
                    "stray_wasm",
                    "script plugin (entry: \"plugin.js\") must not contain plugin.wasm",
                    "remove plugin.wasm or switch entry to \"plugin.wasm\"",
                );
            }
            match read_package_file(root, SCRIPT_ENTRY, SCRIPT_MAX_BYTES) {
                Err(ReadFileError::TooLarge(reason)) => report.push(
                    SCRIPT_ENTRY,
                    plugin_id.clone(),
                    "entry",
                    "too_large",
                    reason,
                    "keep plugin.js within 1 MiB",
                ),
                Err(ReadFileError::Other(reason)) => report.push(
                    SCRIPT_ENTRY,
                    plugin_id.clone(),
                    "entry",
                    "missing_entry",
                    reason,
                    "package the script entry at plugin.js",
                ),
                Ok(bytes) => {
                    account_entry_bytes(SCRIPT_ENTRY, bytes.len(), plugin_id, budget, report);
                    if bytes.starts_with(b"\0asm") {
                        report.push(
                            SCRIPT_ENTRY,
                            plugin_id.clone(),
                            "entry",
                            "invalid_script",
                            "plugin.js contains a Wasm binary header instead of JavaScript source",
                            "package UTF-8 JavaScript source at plugin.js or set \"entry\": \"plugin.wasm\"",
                        );
                    } else if !std::str::from_utf8(&bytes).is_ok_and(|s| !s.trim().is_empty()) {
                        report.push(
                            SCRIPT_ENTRY,
                            plugin_id.clone(),
                            "entry",
                            "invalid_script",
                            "plugin.js must be non-empty valid UTF-8 JavaScript source",
                            "save plugin.js as non-empty UTF-8 JavaScript source",
                        );
                    }
                }
            }
        }
        Some(_) => {
            // Invalid entry name is already reported by `validate_manifest_contract`.
        }
        None => {
            if has_wasm {
                report.push(
                    WASM_ENTRY,
                    plugin_id.clone(),
                    "entry",
                    "stray_wasm",
                    "declarative plugin (entry: null) must not contain plugin.wasm",
                    "remove plugin.wasm or set \"entry\": \"plugin.wasm\"",
                );
            }
            if has_script {
                report.push(
                    SCRIPT_ENTRY,
                    plugin_id.clone(),
                    "entry",
                    "stray_script",
                    "declarative plugin (entry: null) must not contain plugin.js",
                    "remove plugin.js or set \"entry\": \"plugin.js\"",
                );
            }
        }
    }
}

fn validate_dir(root: &Path, allow_official: bool) -> Value {
    let mut report = Report::default();
    let manifest_bytes = match read_package_file(root, "plugin.json", MANIFEST_LIMIT as u64) {
        Ok(bytes) => bytes,
        Err(ReadFileError::TooLarge(reason)) => {
            report.push_file(
                "plugin.json",
                "too_large",
                reason,
                "keep plugin.json within 64 KiB",
            );
            return finish(report, None, Value::Null);
        }
        Err(ReadFileError::Other(reason)) => {
            report.push_file(
                "plugin.json",
                "missing_manifest",
                reason,
                "every plugin directory needs a plugin.json no larger than 64 KiB",
            );
            return finish(report, None, Value::Null);
        }
    };
    let manifest = match decode_exact::<Manifest>(&manifest_bytes, MANIFEST_LIMIT) {
        Ok((manifest, _)) => manifest,
        Err(err) => {
            report_decode_error(&mut report, "plugin.json", err);
            return finish(report, None, Value::Null);
        }
    };
    let plugin_id = Some(manifest.id.clone());
    let mut seen_lower = BTreeSet::from(["plugin.json".to_owned()]);
    let mut entry_count = 1usize;
    let mut total_bytes = manifest_bytes.len() as u64;

    validate_manifest_contract(&manifest, &plugin_id, allow_official, &mut report);
    let mut budget = PackageBudget {
        seen_lower: &mut seen_lower,
        entry_count: &mut entry_count,
        total_bytes: &mut total_bytes,
    };
    validate_entry(root, &manifest, &plugin_id, &mut budget, &mut report);
    let assets = collect_assets(root, budget, &mut report);

    let mut validator = Validator {
        root,
        api_version: manifest.api_version.as_deref(),
        report,
        assets,
        default_locale_keys: BTreeSet::new(),
        components: Default::default(),
        scope: ScopeUnion::default(),
    };
    validator.validate_theme_fonts(&manifest);
    validator.validate_locales(&manifest);
    validator.validate_workbench(&manifest);
    validator.validate_component_slots(&manifest);

    let has_views = manifest.workbench.is_some() || !manifest.component_slots.is_empty();
    let derived = if has_views {
        validator.scope.into_json()
    } else {
        Value::Null
    };
    finish(validator.report, Some(&manifest), derived)
}

fn finish(report: Report, manifest: Option<&Manifest>, derived_scope: Value) -> Value {
    let identity = manifest.map(|m| {
        json!({
            "id": m.id,
            "version": m.version,
            "permissions": m.permissions,
            "entry": m.entry,
        })
    });
    if report.diagnostics.is_empty() {
        json!({
            "ok": true,
            "api_version": PLUGIN_API_VERSION,
            "plugin": identity,
            "derived_scope": derived_scope,
        })
    } else {
        json!({
            "ok": false,
            "api_version": PLUGIN_API_VERSION,
            "plugin": identity,
            "diagnostics": report.diagnostics,
        })
    }
}

fn usage() -> ExitCode {
    eprintln!("usage: validate-manifest --dir <plugin-dir> [--allow-official]");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let mut dir: Option<PathBuf> = None;
    let mut allow_official = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--dir") => match args.next() {
                Some(value) => dir = Some(PathBuf::from(value)),
                None => return usage(),
            },
            Some("--allow-official") => allow_official = true,
            Some("-h" | "--help") => {
                println!("usage: validate-manifest --dir <plugin-dir> [--allow-official]");
                return ExitCode::SUCCESS;
            }
            _ => return usage(),
        }
    }
    let Some(dir) = dir else {
        return usage();
    };
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.is_dir() => {}
        _ => {
            eprintln!("error: {} is not a plugin directory", dir.display());
            return ExitCode::from(2);
        }
    }
    let report = validate_dir(&dir, allow_official);
    let ok = report.get("ok").and_then(Value::as_bool) == Some(true);
    match serde_json::to_string_pretty(&report) {
        Ok(text) => println!("{text}"),
        Err(_) => return ExitCode::from(2),
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
