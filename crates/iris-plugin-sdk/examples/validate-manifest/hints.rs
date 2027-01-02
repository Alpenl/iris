//! Diagnostic report types, scope aggregation, object-id lookup, and actionable hints.

use std::collections::{BTreeMap, BTreeSet};

use iris_plugin_sdk::api::DerivedWorkbenchScope;
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Serialize)]
pub(crate) struct Diagnostic {
    pub(crate) file: String,
    pub(crate) object_id: Option<String>,
    pub(crate) field: String,
    pub(crate) code: String,
    pub(crate) reason: String,
    pub(crate) hint: String,
}

#[derive(Default)]
pub(crate) struct Report {
    pub(crate) diagnostics: Vec<Diagnostic>,
}

impl Report {
    pub(crate) fn push(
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

    pub(crate) fn push_file(
        &mut self,
        file: &str,
        code: &str,
        reason: impl Into<String>,
        hint: impl Into<String>,
    ) {
        self.push(file, None, "", code, reason, hint);
    }
}

/// Resolves the nearest enclosing node `id` for a canonical validator path such as
/// `root.children[1].item.label`.
pub(crate) fn resolve_object_id(doc: &Value, path: &str) -> Option<String> {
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

pub(crate) fn view_hint(code: &str) -> &'static str {
    match code {
        "component_role" | "component_layout" | "component_button" => {
            "put the labelled control in a component slot flow outside canvases, lists and fallback"
        }
        "component_runtime" => "declare a Wasm entry and component_use on API 0.1.2 or later",
        "component_command" => "target an existing command in this package",
        "component_overlay" => "declare ui_overlay and check the actual grant",
        "component_signature_conflict" | "component_field" => {
            "use one local field type and command input across all contributions"
        }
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
        "button_set_volume" | "invalid_range_shape" => {
            "use a bar `range` bound to `playback.volume` with action `set_volume`"
        }
        "invalid_range_binding" | "invalid_range_action" => {
            "pair `playback.position` with `seek_absolute` or `playback.volume` with `set_volume`"
        }
        "invalid_playback_format" => {
            "omit `format` or use `plain`, `time` for playback.duration, or `percent` for playback.volume"
        }
        "playback_control_context" => {
            "place the control outside repeated items in the main view or a component"
        }
        "playlist_context" => "declare a single `playback_list` in the main view",
        "cover_size" => "choose a `media_cover` size between 16 and 160 logical pixels",
        "playback_node_context" => {
            "move this playback node to a flow outside item templates, canvases and regions"
        }
        "media_view_context" => {
            "use each timed text or audio view once per main or auxiliary layout, outside item templates"
        }
        "playback_api_version" => {
            "raise `api_version` in plugin.json or remove the new playback controls"
        }
        "workbench_ext_api_version" => {
            "raise `api_version` to 0.1.5 or later in plugin.json to use RTL layout direction, alignment, or directional padding"
        }
        "missing_font_asset" | "unsafe_font_asset" | "invalid_font_asset" => {
            "package a valid single-face TTF/OTF font (<= 4 MiB) under `assets/` with intact SFNT checksums"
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

pub(crate) fn manifest_field(message: &str) -> &'static str {
    match message {
        "unsupported protocol or ABI" => "protocol",
        "invalid api_version" => "api_version",
        "invalid plugin identity" => "id",
        "invalid plugin name" => "name",
        "invalid plugin version" => "version",
        "invalid plugin author" => "author",
        "invalid plugin description" => "description",
        "entry must be plugin.wasm" | "entry must be plugin.wasm or plugin.js" => "entry",
        "script entry plugin.js requires API 0.0.10" => "api_version",
        "script plugin version must use 0.0.x" => "version",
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

pub(crate) fn manifest_hint(field: &str) -> &'static str {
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
            "use `\"entry\": \"plugin.wasm\"` or `\"plugin.js\"`, or declare a theme, preset, workbench, or component slot"
        }
        "theme" => {
            "use valid #RRGGBB[AA] colors, finite metrics in range, <= 128 icons, safe static SVGs, and valid TTF/OTF font assets (API >= 0.1.5 for fonts/direction)"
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
        "actions": scope.actions.iter().map(|a| a.as_str()).collect::<Vec<_>>(),
        "auxiliary_targets": scope.auxiliary_targets,
        "region_ids": scope.region_ids,
        "slot_accepts": scope.slot_accepts,
        "has_viewport": scope.has_viewport,
        "has_content_panel": scope.has_content_panel,
        "node_count": scope.node_count,
    })
}

#[derive(Default)]
pub(crate) struct ScopeUnion {
    views: BTreeMap<String, Value>,
    bindings: BTreeSet<String>,
    actions: BTreeSet<String>,
    auxiliary_targets: BTreeSet<String>,
    region_ids: BTreeSet<String>,
    slot_accepts: BTreeSet<String>,
    has_viewport: bool,
    pub(crate) has_content_panel: bool,
}

impl ScopeUnion {
    pub(crate) fn add(&mut self, file: &str, scope: &DerivedWorkbenchScope, report: &mut Report) {
        self.bindings
            .extend(scope.bindings.iter().map(|b| b.as_str().to_owned()));
        self.actions
            .extend(scope.actions.iter().map(|a| a.as_str().to_owned()));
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
        self.has_content_panel |= scope.has_content_panel;
        self.views.insert(file.to_owned(), scope_json(scope));
    }

    pub(crate) fn into_json(self) -> Value {
        json!({
            "views": self.views,
            "bindings": self.bindings,
            "actions": self.actions,
            "auxiliary_targets": self.auxiliary_targets,
            "region_ids": self.region_ids,
            "slot_accepts": self.slot_accepts,
            "has_viewport": self.has_viewport,
            "has_content_panel": self.has_content_panel,
        })
    }
}
