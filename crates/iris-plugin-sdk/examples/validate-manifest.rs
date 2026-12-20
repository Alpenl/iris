//! Canonical standalone plugin package validator (zero `libmpv`, zero `gpui`).
//!
//! Validates an unpacked plugin directory with the exact `iris-api` contracts the host
//! loader uses: strict exact JSON decoding (duplicate keys, nesting, unknown keys),
//! `Manifest::validate`, compatible `api_version`, Wasm entry magic, declarative workbench
//! views (`validate_workbench_view`), auxiliary views, component slot views, packaged
//! locale catalogs, and safe static SVG assets.
//!
//! ```text
//! cargo run --locked --offline -p iris-plugin-sdk --example validate-manifest -- --dir <plugin-dir>
//! ```
//!
//! Prints one JSON report on stdout and exits `0` (valid), `1` (rejected), or `2` (usage).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use iris_plugin_sdk::api::{
    ApiCompatibility, DerivedWorkbenchScope, ENTRY_LIMIT, EXPANDED_LIMIT, LOCALE_JSON_LIMIT,
    LocaleCatalog, PLUGIN_API_VERSION, VIEW_JSON_LIMIT, WASM_LIMIT, WorkbenchDiagnostic,
    WorkbenchValidationContext, WorkbenchViewDoc, check_api_compatibility, is_reserved_official_id,
    is_safe_asset_path, v2::Manifest, validate_package_path, validate_safe_svg,
    validate_workbench_view,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

const MANIFEST_LIMIT: usize = iris_plugin_sdk::api::v2::MESSAGE_LIMIT;
const VIEW_LIMIT: usize = VIEW_JSON_LIMIT;
const LOCALE_LIMIT: usize = LOCALE_JSON_LIMIT;
const WASM_MAX_BYTES: u64 = WASM_LIMIT as u64;
const EXPANDED_MAX_BYTES: u64 = EXPANDED_LIMIT as u64;
const WASM_HEADER: &[u8; 8] = b"\0asm\x01\0\0\0";
const MAX_ASSET_DEPTH: usize = 16;

#[derive(Serialize)]
struct Diagnostic {
    file: String,
    object_id: Option<String>,
    field: String,
    code: String,
    reason: String,
    hint: String,
}

#[derive(Default)]
struct Report {
    diagnostics: Vec<Diagnostic>,
}

impl Report {
    fn push(
        &mut self,
        file: &str,
        object_id: Option<String>,
        field: &str,
        code: &str,
        reason: impl Into<String>,
        hint: impl Into<String>,
    ) {
        self.diagnostics.push(Diagnostic {
            file: file.to_owned(),
            object_id,
            field: field.to_owned(),
            code: code.to_owned(),
            reason: reason.into(),
            hint: hint.into(),
        });
    }
}

enum DecodeError {
    TooLarge(usize),
    Malformed(String),
    Schema { field: String, message: String },
    UnknownKey(String),
}

/// Strict exact decoding: bounded duplicate-key/depth/finite check via the SDK's shared
/// validator, typed decode, then round-trip key parity so keys silently ignored by serde
/// (internally tagged unit variants) are rejected exactly like `iris-base::bounded_json::decode_exact`.
fn decode_exact<T: DeserializeOwned + Serialize>(
    bytes: &[u8],
    limit: usize,
) -> Result<(T, Value), DecodeError> {
    if bytes.len() > limit {
        return Err(DecodeError::TooLarge(limit));
    }
    let wire: Value = match iris_plugin_sdk::json::decode(bytes, limit) {
        Ok(v) => v,
        Err(_) => {
            return Err(DecodeError::Malformed(
                match serde_json::from_slice::<Value>(bytes) {
                    Err(e) => format!("invalid JSON: {e}"),
                    Ok(_) => "duplicate object key, nesting deeper than 32, or non-finite number"
                        .to_owned(),
                },
            ));
        }
    };
    let value: T = serde_json::from_slice(bytes).map_err(|e| {
        let message = e.to_string();
        DecodeError::Schema {
            field: backticked_after(&message, &["unknown field", "missing field"])
                .unwrap_or_default(),
            message,
        }
    })?;
    let normalized = serde_json::to_value(&value)
        .map_err(|e| DecodeError::Malformed(format!("cannot normalize: {e}")))?;
    if let Some(path) = first_unknown_key(&wire, &normalized, "") {
        return Err(DecodeError::UnknownKey(path));
    }
    Ok((value, wire))
}

fn backticked_after(message: &str, prefixes: &[&str]) -> Option<String> {
    prefixes.iter().find_map(|prefix| {
        let rest = &message[message.find(prefix)? + prefix.len()..];
        let start = rest.find('`')? + 1;
        let end = rest[start..].find('`')? + start;
        Some(rest[start..end].to_owned())
    })
}

fn first_unknown_key(input: &Value, normalized: &Value, path: &str) -> Option<String> {
    match (input, normalized) {
        (Value::Object(a), Value::Object(b)) => a.iter().find_map(|(key, value)| {
            let child = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            match b.get(key) {
                None => Some(child),
                Some(other) => first_unknown_key(value, other, &child),
            }
        }),
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                return Some(path.to_owned());
            }
            a.iter()
                .zip(b)
                .enumerate()
                .find_map(|(i, (x, y))| first_unknown_key(x, y, &format!("{path}[{i}]")))
        }
        _ => None,
    }
}

fn report_decode_error(report: &mut Report, file: &str, err: DecodeError) {
    match err {
        DecodeError::TooLarge(limit) => report.push(
            file,
            None,
            "",
            "too_large",
            format!("file exceeds {limit} bytes"),
            "split or simplify the document",
        ),
        DecodeError::Malformed(message) => report.push(
            file,
            None,
            "",
            "malformed_json",
            message,
            "fix the JSON syntax; duplicate keys are rejected",
        ),
        DecodeError::Schema { field, message } => report.push(
            file,
            None,
            &field,
            "schema",
            message,
            "match the field names and value types of the Plugin API schema exactly",
        ),
        DecodeError::UnknownKey(path) => report.push(
            file,
            None,
            &path,
            "unknown_key",
            format!("unknown key `{path}` is not part of the Plugin API schema"),
            "remove the key; unknown keys are rejected rather than ignored",
        ),
    }
}

enum ReadFileError {
    TooLarge(String),
    Other(String),
}

/// Reads `rel` inside `root`, refusing symlinked components, non-regular files, and oversize files.
fn read_package_file(root: &Path, rel: &str, limit: u64) -> Result<Vec<u8>, ReadFileError> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(ReadFileError::Other(format!(
            "`{rel}` is not a safe relative package path"
        )));
    }
    let mut current = root.to_path_buf();
    for component in rel_path.components() {
        current.push(component);
        let meta = std::fs::symlink_metadata(&current)
            .map_err(|_| ReadFileError::Other(format!("`{rel}` does not exist in the package")))?;
        if meta.file_type().is_symlink() {
            return Err(ReadFileError::Other(format!("`{rel}` traverses a symlink")));
        }
    }
    let meta =
        std::fs::symlink_metadata(&current).map_err(|e| ReadFileError::Other(e.to_string()))?;
    if !meta.is_file() {
        return Err(ReadFileError::Other(format!(
            "`{rel}` is not a regular file"
        )));
    }
    if meta.len() > limit {
        return Err(ReadFileError::TooLarge(format!(
            "`{rel}` exceeds {limit} bytes"
        )));
    }
    std::fs::read(&current).map_err(|e| ReadFileError::Other(format!("cannot read `{rel}`: {e}")))
}

struct AssetWalkState<'a> {
    seen_lower: &'a mut BTreeSet<String>,
    entry_count: &'a mut usize,
    total_bytes: &'a mut u64,
    reported_entry_limit: bool,
    reported_expanded_limit: bool,
    out: BTreeSet<String>,
    report: &'a mut Report,
}

fn collect_assets(
    root: &Path,
    seen_lower: &mut BTreeSet<String>,
    entry_count: &mut usize,
    total_bytes: &mut u64,
    report: &mut Report,
) -> BTreeSet<String> {
    fn walk(dir: &Path, rel: &str, depth: usize, state: &mut AssetWalkState<'_>) {
        if depth > MAX_ASSET_DEPTH {
            state.report.push(
                rel,
                None,
                "",
                "asset_depth",
                format!("assets nesting exceeds {MAX_ASSET_DEPTH} levels"),
                "flatten the assets directory",
            );
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            state.report.push(
                rel,
                None,
                "",
                "asset_io",
                "cannot list directory",
                "ensure the assets directory is readable",
            );
            return;
        };
        let mut names: Vec<_> = entries.filter_map(Result::ok).collect();
        names.sort_by_key(|e| e.file_name());
        for entry in names {
            *state.entry_count = state.entry_count.saturating_add(1);
            if *state.entry_count > ENTRY_LIMIT {
                if !state.reported_entry_limit {
                    state.reported_entry_limit = true;
                    state.report.push(
                        rel,
                        None,
                        "",
                        "entry_limit",
                        format!("package exceeds ENTRY_LIMIT ({ENTRY_LIMIT}) entries"),
                        "reduce the number of packaged files and directories",
                    );
                }
                return;
            }
            let raw_name = entry.file_name();
            let Some(name) = raw_name.to_str() else {
                state.report.push(
                    rel,
                    None,
                    "",
                    "invalid_asset_path",
                    "asset entry name is not valid UTF-8",
                    "use ASCII path segments matching [A-Za-z0-9._-]",
                );
                continue;
            };
            let child_rel = format!("{rel}/{name}");
            if let Err(reason) = validate_package_path(&child_rel) {
                state.report.push(
                    &child_rel,
                    None,
                    "",
                    "invalid_asset_path",
                    format!("`{child_rel}` is not a valid package path: {reason}"),
                    "use ASCII path segments matching [A-Za-z0-9._-], <= 240 chars, no trailing dots, and no Windows reserved names",
                );
            }
            if !state.seen_lower.insert(child_rel.to_ascii_lowercase()) {
                state.report.push(
                    &child_rel,
                    None,
                    "",
                    "duplicate_asset_path",
                    format!("case-insensitive duplicate package entry `{child_rel}`"),
                    "give every asset file and directory a case-insensitively unique path",
                );
            }
            let meta = match std::fs::symlink_metadata(entry.path()) {
                Ok(meta) => meta,
                Err(err) => {
                    state.report.push(
                        &child_rel,
                        None,
                        "",
                        "asset_io",
                        format!("cannot inspect `{child_rel}`: {err}"),
                        "ensure every entry in assets/ is a readable regular file or directory",
                    );
                    continue;
                }
            };
            if meta.file_type().is_symlink() {
                state.report.push(
                    &child_rel,
                    None,
                    "",
                    "asset_symlink",
                    "symlinks are rejected in packages",
                    "replace the symlink with a regular file",
                );
            } else if meta.is_dir() {
                walk(&entry.path(), &child_rel, depth + 1, state);
            } else if meta.is_file() {
                *state.total_bytes = state.total_bytes.saturating_add(meta.len());
                if *state.total_bytes > EXPANDED_MAX_BYTES && !state.reported_expanded_limit {
                    state.reported_expanded_limit = true;
                    state.report.push(
                        &child_rel,
                        None,
                        "",
                        "package_too_large",
                        format!("expanded package size exceeds {EXPANDED_LIMIT} bytes (64 MiB)"),
                        "shrink or remove large assets so total package size stays within 64 MiB",
                    );
                }
                state.out.insert(child_rel);
            } else {
                state.report.push(
                    &child_rel,
                    None,
                    "",
                    "asset_non_regular",
                    format!("non-regular filesystem object `{child_rel}` is rejected in packages"),
                    "remove FIFOs, sockets, and device nodes from assets/",
                );
            }
        }
    }

    // Reject case-colliding root package entries on case-sensitive filesystems
    // (e.g. `Plugin.json`, `PLUGIN.WASM`, `ASSETS`).
    if let Ok(entries) = std::fs::read_dir(root) {
        let mut root_names: Vec<_> = entries.filter_map(Result::ok).collect();
        root_names.sort_by_key(|e| e.file_name());
        for entry in root_names {
            if let Some(name) = entry.file_name().to_str() {
                let lower = name.to_ascii_lowercase();
                if matches!(lower.as_str(), "plugin.json" | "plugin.wasm" | "assets")
                    && name != lower
                {
                    report.push(
                        name,
                        None,
                        "",
                        "duplicate_asset_path",
                        format!(
                            "package entry `{name}` collides case-insensitively with `{lower}`"
                        ),
                        "use exact lowercase names (`plugin.json`, `plugin.wasm`, `assets`)",
                    );
                }
            }
        }
    }

    let mut state = AssetWalkState {
        seen_lower,
        entry_count,
        total_bytes,
        reported_entry_limit: false,
        reported_expanded_limit: false,
        out: BTreeSet::new(),
        report,
    };
    let assets = root.join("assets");
    match std::fs::symlink_metadata(&assets) {
        Ok(meta) if meta.file_type().is_symlink() => state.report.push(
            "assets",
            None,
            "",
            "asset_symlink",
            "assets/ must not be a symlink",
            "use a real directory",
        ),
        Ok(meta) if meta.is_dir() => {
            *state.entry_count = state.entry_count.saturating_add(1);
            if *state.entry_count > ENTRY_LIMIT {
                state.reported_entry_limit = true;
                state.report.push(
                    "assets",
                    None,
                    "",
                    "entry_limit",
                    format!("package exceeds ENTRY_LIMIT ({ENTRY_LIMIT}) entries"),
                    "reduce the number of packaged files and directories",
                );
                return state.out;
            }
            if !state.seen_lower.insert("assets".to_owned()) {
                state.report.push(
                    "assets",
                    None,
                    "",
                    "duplicate_asset_path",
                    "case-insensitive duplicate package entry `assets`",
                    "ensure only one `assets` directory exists",
                );
            }
            walk(&assets, "assets", 1, &mut state);
        }
        Ok(_) => state.report.push(
            "assets",
            None,
            "",
            "asset_non_regular",
            "assets must be a directory",
            "replace `assets` with a directory or remove it",
        ),
        Err(_) => {}
    }
    state.out
}

/// Resolves the nearest enclosing node `id` for a canonical validator path such as
/// `root.children[1].item.label`.
fn resolve_object_id(doc: &Value, path: &str) -> Option<String> {
    let mut node = doc;
    let mut last_id = node.get("id").and_then(Value::as_str).map(str::to_owned);
    for segment in path.split('.').skip(1) {
        let (name, index) = match segment.split_once('[') {
            Some((name, idx)) => (name, idx.trim_end_matches(']').parse::<usize>().ok()),
            None => (segment, None),
        };
        node = node.get(name)?;
        if let Some(i) = index {
            node = node.get(i)?;
        }
        if node.get("kind").is_some()
            && let Some(id) = node.get("id").and_then(Value::as_str)
        {
            last_id = Some(id.to_owned());
        }
    }
    last_id
}

fn view_hint(code: &str) -> &'static str {
    match code {
        "duplicate_id" => "give every interactive node a unique `id` within its view or page",
        "duplicate_region_id" => {
            "give every workbench `region` a unique `id` across all views and component slots"
        }
        "duplicate_viewport" => {
            "keep at most one `viewport` visible at a time; split players into separate pages"
        }
        "unknown_pages_start" => "set `pages.start` to the `id` of one of its direct child pages",
        "unknown_auxiliary_target" | "missing_auxiliary_target" => {
            "declare the target in `workbench.auxiliary[].id` or fix the button `target`"
        }
        "unknown_page_target" | "missing_page_target" => {
            "point `target` at a page `id` inside an enclosing `pages` container"
        }
        "item_binding_outside_template" => {
            "use `item.*` bindings only inside `list.item` or `grid.item`"
        }
        "button_seek_absolute" => "use a `range` bound to `playback.position` for seeking",
        "invalid_range_binding" | "invalid_range_action" => {
            "a `range` must bind `playback.position` with action `seek_absolute`"
        }
        "invalid_geometry" => {
            "use finite, positive sizes/radii/steps and a non-zero arc `sweep_deg`"
        }
        "missing_svg_asset" | "unsafe_svg_asset" => {
            "package the SVG under `assets/` and reference its exact path"
        }
        "missing_locale_key" | "invalid_locale_key" => {
            "add the key to the default locale catalog declared in `locales`"
        }
        "auxiliary_viewport_forbidden" | "auxiliary_nested_open" => {
            "auxiliary windows and component slots cannot host a viewport or open other auxiliary windows"
        }
        "interactive_in_region" | "viewport_in_region" | "slot_in_region" => {
            "`region.fallback` may contain only decorative nodes"
        }
        "max_nodes" | "max_depth" => "simplify the view tree",
        _ => "see the declarative workbench contract in the Plugin API documentation",
    }
}

fn manifest_field(message: &str) -> &'static str {
    match message {
        "unsupported protocol or ABI" => "protocol",
        "invalid api_version" => "api_version",
        "invalid plugin identity" => "id",
        "invalid plugin name" => "name",
        "invalid plugin version" => "version",
        "invalid plugin author" => "author",
        "invalid plugin description" => "description",
        "entry must be plugin.wasm" => "entry",
        "duplicate permission" => "permissions",
        "invalid subscribe event" => "subscribe_events",
        "invalid sensitive key" => "sensitive_keys",
        "invalid settings command" => "settings_command_id",
        "invalid source descriptor" | "too many sources" => "sources",
        m if m.starts_with("missing module") => "entry",
        m if m.contains("source provider") => "source_provider",
        m if m.contains("command") => "commands",
        m if m.contains("subtitle_transfer") || m.contains("subtitle_translate") => {
            "subtitle_transfer"
        }
        m if m.contains("workbench") => "workbench",
        m if m.contains("locale") => "locales",
        m if m.contains("component slot") => "component_slots",
        m if m.contains("auto rule") || m.contains("auto_rules") => "auto_rules",
        m if m.contains("preset") => "preset",
        m if m.contains("theme") => "theme",
        m if m.contains("network") => "network",
        m if m.contains("url_pattern") => "url_patterns",
        _ => "",
    }
}

fn manifest_hint(field: &str) -> &'static str {
    match field {
        "name" | "version" => "use non-empty single-line UTF-8 text without control or bidi chars",
        "author" | "description" => {
            "stay within byte limits (author <= 256B, description <= 2048B) without disallowed control or bidi chars"
        }
        "settings_command_id" => {
            "declare a command with this id in `commands`, or remove `settings_command_id`"
        }
        "source_provider" => {
            "`source_provider.add_command_id` must name a declared command and use valid single-line labels"
        }
        "entry" => {
            "use `\"entry\": \"plugin.wasm\"`, or declare a theme, preset, workbench, or component slot"
        }
        "theme" => {
            "use valid #RRGGBB[AA] colors, finite metrics in range, <= 128 icons, and safe static SVGs"
        }
        "preset" => {
            "use single-line preset metadata, a built-in/self theme, and playback/layout values within host bounds"
        }
        "network" => {
            "use valid hostnames/IPs, non-zero ports (1..=65535), and valid transport schemes without TCP/IP wildcards"
        }
        "url_patterns" => {
            "use `http|https|*://[*.]host[:port]/path[*]` patterns without queries, fragments, or userinfo"
        }
        "subtitle_transfer" => {
            "`subtitle_translate` requires `subtitle_transfer`; host_mediated needs 1..=8 https endpoints and no raw network capabilities"
        }
        "workbench" => {
            "check workbench view/icon paths (assets/*.json, assets/*.svg), window sizes, and auxiliary ids"
        }
        "locales" => {
            "`locales.default_locale` must be one of `locales.files`, each under assets/*.json"
        }
        "auto_rules" => "auto rules need a Wasm entry and the control_playback capability",
        _ => "see the Plugin API manifest documentation",
    }
}

fn scope_json(scope: &DerivedWorkbenchScope) -> Value {
    json!({
        "bindings": scope.bindings.iter().map(|b| b.as_str()).collect::<Vec<_>>(),
        "actions": scope.actions.iter().filter_map(|a| serde_json::to_value(a).ok()).collect::<Vec<_>>(),
        "auxiliary_targets": scope.auxiliary_targets,
        "region_ids": scope.region_ids,
        "slot_accepts": scope.slot_accepts,
        "has_viewport": scope.has_viewport,
        "node_count": scope.node_count,
    })
}

#[derive(Default)]
struct ScopeUnion {
    views: BTreeMap<String, Value>,
    bindings: BTreeSet<String>,
    actions: BTreeSet<String>,
    auxiliary_targets: BTreeSet<String>,
    region_ids: BTreeSet<String>,
    slot_accepts: BTreeSet<String>,
    has_viewport: bool,
}

impl ScopeUnion {
    fn add(&mut self, file: &str, scope: &DerivedWorkbenchScope, report: &mut Report) {
        self.bindings
            .extend(scope.bindings.iter().map(|b| b.as_str().to_owned()));
        self.actions.extend(
            scope
                .actions
                .iter()
                .filter_map(|a| serde_json::to_value(a).ok())
                .filter_map(|v| v.as_str().map(str::to_owned)),
        );
        self.auxiliary_targets
            .extend(scope.auxiliary_targets.iter().cloned());
        for region_id in &scope.region_ids {
            if !self.region_ids.insert(region_id.clone()) {
                report.push(
                    file,
                    Some(region_id.clone()),
                    &format!("region.{region_id}"),
                    "duplicate_region_id",
                    format!("duplicate region id `{region_id}` across workbench views"),
                    view_hint("duplicate_region_id"),
                );
            }
        }
        self.slot_accepts.extend(scope.slot_accepts.iter().cloned());
        self.has_viewport |= scope.has_viewport;
        self.views.insert(file.to_owned(), scope_json(scope));
    }

    fn into_json(self) -> Value {
        json!({
            "views": self.views,
            "bindings": self.bindings,
            "actions": self.actions,
            "auxiliary_targets": self.auxiliary_targets,
            "region_ids": self.region_ids,
            "slot_accepts": self.slot_accepts,
            "has_viewport": self.has_viewport,
        })
    }
}

struct Validator<'a> {
    root: &'a Path,
    report: Report,
    assets: BTreeSet<String>,
    default_locale_keys: BTreeSet<String>,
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
        match read_package_file(self.root, path, EXPANDED_MAX_BYTES) {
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

    fn validate_view(&mut self, file: &str, ctx: &WorkbenchValidationContext) {
        if !is_safe_asset_path(file, ".json") {
            // Manifest::validate already reported the unsafe declaration.
            return;
        }
        let bytes = match read_package_file(self.root, file, VIEW_LIMIT as u64) {
            Ok(bytes) => bytes,
            Err(ReadFileError::TooLarge(reason)) => {
                self.report.push(
                    file,
                    None,
                    "",
                    "too_large",
                    reason,
                    "split or simplify the workbench view JSON so it stays within 64 KiB",
                );
                return;
            }
            Err(ReadFileError::Other(reason)) => {
                self.report.push(
                    file,
                    None,
                    "",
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
        match validate_workbench_view(file, &doc.root, ctx) {
            Ok(scope) => self.scope.add(file, &scope, &mut self.report),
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

fn validate_dir(root: &Path, allow_official: bool) -> Value {
    let mut report = Report::default();
    let manifest_bytes = match read_package_file(root, "plugin.json", MANIFEST_LIMIT as u64) {
        Ok(bytes) => bytes,
        Err(ReadFileError::TooLarge(reason)) => {
            report.push(
                "plugin.json",
                None,
                "",
                "too_large",
                reason,
                "keep plugin.json within 64 KiB",
            );
            return finish(report, None, Value::Null);
        }
        Err(ReadFileError::Other(reason)) => {
            report.push(
                "plugin.json",
                None,
                "",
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

    match manifest.entry.as_deref() {
        Some(entry) => match read_package_file(root, entry, WASM_MAX_BYTES) {
            Err(ReadFileError::TooLarge(reason)) => report.push(
                entry,
                plugin_id.clone(),
                "entry",
                "too_large",
                reason,
                "optimize and strip plugin.wasm so it stays within 16 MiB",
            ),
            Err(ReadFileError::Other(reason)) => report.push(
                entry,
                plugin_id.clone(),
                "entry",
                "missing_entry",
                reason,
                "build the guest to wasm32-unknown-unknown and place it at plugin.wasm",
            ),
            Ok(bytes) => {
                entry_count = entry_count.saturating_add(1);
                seen_lower.insert(entry.to_ascii_lowercase());
                total_bytes = total_bytes.saturating_add(bytes.len() as u64);
                if total_bytes > EXPANDED_MAX_BYTES {
                    report.push(
                        entry,
                        plugin_id.clone(),
                        "entry",
                        "package_too_large",
                        format!("expanded package size exceeds {EXPANDED_LIMIT} bytes (64 MiB)"),
                        "shrink plugin.wasm or assets so total package size stays within 64 MiB",
                    );
                }
                if !bytes.starts_with(WASM_HEADER) {
                    report.push(
                        entry,
                        plugin_id.clone(),
                        "entry",
                        "wasm_magic",
                        "entry does not start with the Wasm v1 header `\\0asm`",
                        "package the compiled .wasm module, not source or text",
                    );
                }
            }
        },
        None => {
            if std::fs::symlink_metadata(root.join("plugin.wasm")).is_ok() {
                report.push(
                    "plugin.wasm",
                    plugin_id.clone(),
                    "entry",
                    "stray_wasm",
                    "declarative plugin (entry: null) must not contain plugin.wasm",
                    "remove plugin.wasm or set \"entry\": \"plugin.wasm\"",
                );
            }
        }
    }

    let assets = collect_assets(
        root,
        &mut seen_lower,
        &mut entry_count,
        &mut total_bytes,
        &mut report,
    );
    let mut validator = Validator {
        root,
        report,
        assets,
        default_locale_keys: BTreeSet::new(),
        scope: ScopeUnion::default(),
    };

    if let Some(locales) = &manifest.locales {
        for (tag, path) in &locales.files {
            if !is_safe_asset_path(path, ".json") {
                continue;
            }
            let bytes = match read_package_file(root, path, LOCALE_LIMIT as u64) {
                Ok(bytes) => bytes,
                Err(ReadFileError::TooLarge(reason)) => {
                    validator.report.push(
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
                    validator.report.push(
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
                Err(err) => report_decode_error(&mut validator.report, path, err),
                Ok((catalog, _)) => {
                    if let Err(message) = catalog.validate() {
                        validator.report.push(
                            path,
                            Some(tag.clone()),
                            "messages",
                            "locale",
                            message,
                            "use valid ids as keys and single-paragraph values up to 1024 bytes",
                        );
                    }
                    if *tag == locales.default_locale {
                        validator.default_locale_keys = catalog.key_set();
                    }
                }
            }
        }
    }

    if let Some(workbench) = &manifest.workbench {
        for (icon_id, path) in &workbench.icons {
            validator.check_svg_asset(
                "plugin.json",
                Some(icon_id.clone()),
                "workbench.icons",
                path,
            );
        }
        let auxiliary_ids = workbench.auxiliary_id_set();
        let base = WorkbenchValidationContext {
            is_auxiliary: false,
            auxiliary_ids,
            available_assets: Some(validator.assets.clone()),
            default_locale_keys: Some(validator.default_locale_keys.clone()),
        };
        validator.validate_view(&workbench.view, &base);
        let aux_ctx = WorkbenchValidationContext {
            is_auxiliary: true,
            ..base
        };
        for aux in &workbench.auxiliary {
            validator.validate_view(&aux.view, &aux_ctx);
        }
    }

    if !manifest.component_slots.is_empty() {
        let slot_ctx = WorkbenchValidationContext {
            is_auxiliary: true,
            auxiliary_ids: BTreeSet::new(),
            available_assets: Some(validator.assets.clone()),
            default_locale_keys: Some(validator.default_locale_keys.clone()),
        };
        for slot in &manifest.component_slots {
            validator.validate_view(&slot.view, &slot_ctx);
        }
    }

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
