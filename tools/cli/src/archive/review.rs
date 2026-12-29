//! Compare two already checked declarations. Preserve the normal candidate
//! report. Only stable identifiers and field names leave the comparison.
use super::{Checked, open};
use crate::{Diagnostic, MANIFEST, input::Request};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn permissions(wire: &Value) -> BTreeSet<&str> {
    wire["permissions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// Names are unique within a contribution kind. Delivery contracts can
/// declare multiple versions side by side. Keep them distinct.
pub(super) fn contributions(wire: &Value) -> BTreeMap<String, &Value> {
    let mut entries = BTreeMap::new();
    for field in [
        "commands",
        "dock_panels",
        "sources",
        "component_slots",
        "auto_rules",
        "dependencies",
        "delivery_contracts",
    ] {
        for item in wire[field].as_array().into_iter().flatten() {
            if let Some(id) = item["id"].as_str() {
                let name = if field == "delivery_contracts" {
                    format!("{field}/{id}@{}", item["version"])
                } else {
                    format!("{field}/{id}")
                };
                entries.insert(name, item);
            }
        }
    }
    for field in ["source_provider", "theme", "preset", "workbench", "viewer"] {
        if !wire[field].is_null() {
            entries.insert(field.into(), &wire[field]);
        }
    }
    entries
}

fn comparison(previous: &Checked, candidate: &Checked) -> Result<Value, Diagnostic> {
    let old = &previous.wire;
    let new = &candidate.wire;
    if old["id"] != new["id"] {
        return Err(Diagnostic::new(
            MANIFEST,
            "against.id",
            "IRIS-PLUGIN-001",
            "the selected archives declare different plugin IDs",
            "Select two archives of the same plugin. Check the publisher separately.",
        ));
    }
    let before = permissions(old);
    let after = permissions(new);
    let from = contributions(old);
    let to = contributions(new);
    let mut changed = Vec::new();
    let mut added = Vec::new();
    for (name, value) in &to {
        match from.get(name) {
            None => added.push(name),
            Some(earlier) if earlier != value => changed.push(name),
            Some(_) => (),
        }
    }
    let removed = from
        .keys()
        .filter(|name| !to.contains_key(*name))
        .collect::<Vec<_>>();
    let scopes = [
        "entry",
        "network",
        "local_files",
        "url_patterns",
        "subscribe_events",
        "subtitle_transfer",
        "settings_command_id",
        "viewport_gestures",
        "sensitive_keys",
    ]
    .into_iter()
    .filter(|field| old[*field] != new[*field])
    .collect::<Vec<_>>();
    let prior_api = old["api_version"].as_str().unwrap_or_default();
    let supported =
        iris_api::check_api_compatibility(new["api_version"].as_str(), prior_api).is_compatible();
    Ok(json!({
        "previous":{
            "version":old["version"],"minimum_api":prior_api,"sha256":previous.report["sha256"],
            "preview_blocker":previous.report["preview_blocker"],
        },
        "same_version_different_bytes":old["version"]==new["version"] && previous.report["sha256"]!=candidate.report["sha256"],
        "previous_api_satisfies_candidate":supported,
        "permissions":{"added":after.difference(&before).collect::<Vec<_>>(),"removed":before.difference(&after).collect::<Vec<_>>()},
        "contributions":{"added":added,"removed":removed,"changed":changed},
        "scope_fields_changed":scopes,
    }))
}

pub(crate) fn check(request: &Request) -> Result<Value, Diagnostic> {
    let mut candidate = open(&request.path, request.sha256.as_deref(), None)?;
    if let Some(prior) = &request.companion {
        let previous = open(&prior.path, Some(&prior.sha256), None).map_err(|mut error| {
            error.field.insert_str(0, "against.");
            error
        })?;
        candidate.report["comparison"] = comparison(&previous, &candidate)?;
    }
    Ok(candidate.report)
}

#[cfg(test)]
mod tests;
