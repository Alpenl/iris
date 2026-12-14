//! Canonical standalone plugin package validator (zero `libmpv`, zero `gpui`).
//!
//! Validates an unpacked plugin directory with the exact `iris-api` contracts the host
//! loader uses: strict exact JSON decoding (duplicate keys, nesting, unknown keys),
//! `Manifest::validate`, exact `api_version`, Wasm entry magic, declarative workbench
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
    ApiCompatibility, DerivedWorkbenchScope, LocaleCatalog, PLUGIN_API_VERSION,
    WorkbenchDiagnostic, WorkbenchValidationContext, WorkbenchViewDoc, check_api_compatibility,
    is_safe_asset_path, v2::Manifest, validate_workbench_view,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

const MANIFEST_LIMIT: usize = iris_plugin_sdk::api::v2::MESSAGE_LIMIT;
const VIEW_LIMIT: usize = 256 * 1024;
const LOCALE_LIMIT: usize = 256 * 1024;
const SVG_LIMIT: usize = 16 * 1024;
const WASM_LIMIT: u64 = 16 * 1024 * 1024;
const WASM_HEADER: &[u8; 8] = b"\0asm\x01\0\0\0";
const MAX_ASSET_ENTRIES: usize = 1024;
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

/// Reads `rel` inside `root`, refusing symlinked components, non-regular files, and oversize files.
fn read_package_file(root: &Path, rel: &str, limit: u64) -> Result<Vec<u8>, String> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(format!("`{rel}` is not a safe relative package path"));
    }
    let mut current = root.to_path_buf();
    for component in rel_path.components() {
        current.push(component);
        let meta = std::fs::symlink_metadata(&current)
            .map_err(|_| format!("`{rel}` does not exist in the package"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("`{rel}` traverses a symlink"));
        }
    }
    let meta = std::fs::symlink_metadata(&current).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("`{rel}` is not a regular file"));
    }
    if meta.len() > limit {
        return Err(format!("`{rel}` exceeds {limit} bytes"));
    }
    std::fs::read(&current).map_err(|e| format!("cannot read `{rel}`: {e}"))
}

fn collect_assets(root: &Path, report: &mut Report) -> BTreeSet<String> {
    fn walk(dir: &Path, rel: &str, depth: usize, out: &mut BTreeSet<String>, report: &mut Report) {
        if depth > MAX_ASSET_DEPTH {
            report.push(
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
            report.push(rel, None, "", "asset_io", "cannot list directory", "");
            return;
        };
        let mut names: Vec<_> = entries.filter_map(Result::ok).collect();
        names.sort_by_key(|e| e.file_name());
        for entry in names {
            let name = entry.file_name().to_string_lossy().into_owned();
            let child_rel = format!("{rel}/{name}");
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                report.push(
                    &child_rel,
                    None,
                    "",
                    "asset_symlink",
                    "symlinks are rejected in packages",
                    "replace the symlink with a regular file",
                );
            } else if meta.is_dir() {
                walk(&entry.path(), &child_rel, depth + 1, out, report);
            } else if meta.is_file() {
                if out.len() >= MAX_ASSET_ENTRIES {
                    report.push(
                        &child_rel,
                        None,
                        "",
                        "asset_count",
                        format!("more than {MAX_ASSET_ENTRIES} asset files"),
                        "remove unused assets",
                    );
                    return;
                }
                out.insert(child_rel);
            }
        }
    }
    let mut out = BTreeSet::new();
    let assets = root.join("assets");
    match std::fs::symlink_metadata(&assets) {
        Ok(meta) if meta.file_type().is_symlink() => report.push(
            "assets",
            None,
            "",
            "asset_symlink",
            "assets/ must not be a symlink",
            "use a real directory",
        ),
        Ok(meta) if meta.is_dir() => walk(&assets, "assets", 1, &mut out, report),
        Ok(_) => report.push(
            "assets",
            None,
            "",
            "asset_io",
            "assets must be a directory",
            "",
        ),
        Err(_) => {}
    }
    out
}

const ALLOWED_SVG_TAGS: &[&str] = &[
    "svg", "g", "path", "circle", "ellipse", "rect", "line", "polyline", "polygon",
];

fn is_forbidden_svg_attr(attr: &str) -> bool {
    let lower = attr.to_ascii_lowercase();
    lower.starts_with("on")
        || lower.ends_with(":href")
        || matches!(
            lower.as_str(),
            "href" | "style" | "filter" | "clip-path" | "mask" | "src"
        )
}

/// Basic static-vector SVG safety subset (mirrors the host whitelist): whitelisted tags only,
/// no scripts/styles/entities/external references/event handlers, bounded intrinsic size.
fn check_safe_svg(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > SVG_LIMIT {
        return Err(format!("SVG exceeds {SVG_LIMIT} bytes"));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "SVG is not UTF-8".to_owned())?;
    let svg = text.trim();
    if svg
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err("SVG contains control characters".into());
    }
    if !svg.starts_with("<svg") || !svg.ends_with("</svg>") {
        return Err("document must be a single root <svg> element".into());
    }
    let lower = svg.to_ascii_lowercase();
    for token in [
        "<!",
        "<?",
        "&#",
        "javascript:",
        "vbscript:",
        "data:",
        "url(",
        "@import",
        "xlink:href",
        "xmlns:xlink",
    ] {
        if lower.contains(token) {
            return Err(format!("forbidden SVG token `{token}`"));
        }
    }
    let mut rest = svg;
    let mut tags = 0usize;
    let mut root_dims = None;
    while let Some(open) = rest.find('<') {
        let close = rest[open..]
            .find('>')
            .ok_or_else(|| "unterminated SVG tag".to_owned())?
            + open;
        let inner = rest[open + 1..close].trim();
        rest = &rest[close + 1..];
        let body = inner.trim_start_matches('/').trim_end_matches('/').trim();
        let name_end = body
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(body.len());
        let name = &body[..name_end];
        if !ALLOWED_SVG_TAGS.contains(&name) {
            return Err(format!("SVG element <{name}> is not allowed"));
        }
        tags += 1;
        if tags > 128 {
            return Err("SVG has more than 128 elements".into());
        }
        if inner.starts_with('/') {
            continue;
        }
        let attrs = parse_svg_attrs(&body[name_end..])?;
        if let Some((bad, _)) = attrs.iter().find(|(k, _)| is_forbidden_svg_attr(k)) {
            return Err(format!("SVG attribute `{bad}` is not allowed"));
        }
        if tags == 1 {
            let get = |key: &str| attrs.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
            root_dims = Some((get("viewBox"), get("width"), get("height")));
        }
    }
    match root_dims {
        Some((Some(viewbox), _, _)) => {
            let nums: Vec<f64> = viewbox
                .split(|c: char| c.is_ascii_whitespace() || c == ',')
                .filter(|s| !s.is_empty())
                .map(str::parse)
                .collect::<Result<_, _>>()
                .map_err(|_| "invalid SVG viewBox".to_owned())?;
            if nums.len() != 4
                || !(1.0..=1024.0).contains(&nums[2])
                || !(1.0..=1024.0).contains(&nums[3])
            {
                return Err("SVG viewBox must have 4 numbers with size 1..=1024".into());
            }
        }
        Some((None, Some(_), Some(_))) => {}
        _ => return Err("root <svg> must declare viewBox or both width and height".into()),
    }
    if tags < 2 {
        return Err("SVG must contain at least one shape".into());
    }
    Ok(())
}

fn parse_svg_attrs(raw: &str) -> Result<Vec<(&str, &str)>, String> {
    let mut out = Vec::new();
    let mut rest = raw.trim_start();
    while !rest.is_empty() {
        let eq = rest
            .find('=')
            .ok_or_else(|| "malformed SVG attribute".to_owned())?;
        let name = rest[..eq].trim();
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-'))
        {
            return Err("malformed SVG attribute name".into());
        }
        if out
            .iter()
            .any(|(k, _): &(&str, &str)| k.eq_ignore_ascii_case(name))
        {
            return Err(format!("duplicate SVG attribute `{name}`"));
        }
        let after = rest[eq + 1..].trim_start();
        let quote = after
            .chars()
            .next()
            .filter(|c| matches!(c, '"' | '\''))
            .ok_or_else(|| "SVG attribute values must be quoted".to_owned())?;
        let end = after[1..]
            .find(quote)
            .ok_or_else(|| "unterminated SVG attribute value".to_owned())?
            + 1;
        out.push((name, &after[1..end]));
        rest = after[end + 1..].trim_start();
    }
    Ok(out)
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
        "entry must be plugin.wasm" => "entry",
        "duplicate permission" => "permissions",
        "invalid subscribe event" => "subscribe_events",
        "invalid sensitive key" => "sensitive_keys",
        "invalid command" | "too many context menu commands" => "commands",
        "invalid settings command" => "settings_command_id",
        "invalid source provider" => "source_provider",
        "invalid source descriptor" | "too many sources" => "sources",
        m if m.starts_with("missing module") => "entry",
        m if m.contains("subtitle_transfer") || m.contains("subtitle_translate") => {
            "subtitle_transfer"
        }
        m if m.contains("workbench") => "workbench",
        m if m.contains("locale") => "locales",
        m if m.contains("component slot") => "component_slots",
        m if m.contains("auto rule") || m.contains("auto_rules") => "auto_rules",
        m if m.contains("preset") => "preset",
        _ => "",
    }
}

fn manifest_hint(field: &str) -> &'static str {
    match field {
        "settings_command_id" => {
            "declare a command with this id in `commands`, or remove `settings_command_id`"
        }
        "source_provider" => "`source_provider.add_command_id` must name a declared command",
        "entry" => {
            "use `\"entry\": \"plugin.wasm\"`, or declare a theme, preset, workbench, or component slot"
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
    fn add(&mut self, file: &str, scope: &DerivedWorkbenchScope) {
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
        self.region_ids.extend(scope.region_ids.iter().cloned());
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
        match read_package_file(self.root, path, SVG_LIMIT as u64) {
            Err(reason) => self.report.push(
                owner_file,
                object_id,
                field,
                "missing_svg_asset",
                reason,
                "package the SVG file at exactly this path",
            ),
            Ok(bytes) => {
                if let Err(reason) = check_safe_svg(&bytes) {
                    self.report.push(
                        path,
                        object_id,
                        field,
                        "unsafe_svg",
                        reason,
                        "use static vector shapes only: no scripts, styles, entities, links, or embedded images",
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
            Err(reason) => {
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
            Ok(scope) => self.scope.add(file, &scope),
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

fn validate_dir(root: &Path) -> Value {
    let mut report = Report::default();
    let manifest_bytes = match read_package_file(root, "plugin.json", MANIFEST_LIMIT as u64) {
        Ok(bytes) => bytes,
        Err(reason) => {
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
    if let Err(message) = manifest.validate() {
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
        Some(entry) => match read_package_file(root, entry, WASM_LIMIT) {
            Err(reason) => report.push(
                entry,
                plugin_id.clone(),
                "entry",
                "missing_entry",
                reason,
                "build the guest to wasm32-unknown-unknown and place it at plugin.wasm",
            ),
            Ok(bytes) if !bytes.starts_with(WASM_HEADER) => report.push(
                entry,
                plugin_id.clone(),
                "entry",
                "wasm_magic",
                "entry does not start with the Wasm v1 header `\\0asm`",
                "package the compiled .wasm module, not source or text",
            ),
            Ok(_) => {}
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

    let assets = collect_assets(root, &mut report);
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
                Err(reason) => {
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
    eprintln!("usage: validate-manifest --dir <plugin-dir>");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let mut dir: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--dir") => match args.next() {
                Some(value) => dir = Some(PathBuf::from(value)),
                None => return usage(),
            },
            Some("-h" | "--help") => {
                println!("usage: validate-manifest --dir <plugin-dir>");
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
    let report = validate_dir(&dir);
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
