//! Declarative optional features. No installation, activation or data access is implied.

use crate::{ApiVersion, is_reserved_official_id, is_valid_id, validate_single_line};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;

const DEPENDENCY_API: ApiVersion = ApiVersion {
    major: 0,
    minor: 1,
    patch: 7,
};
const MAX_DECLARATIONS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryContract {
    pub id: String,
    pub version: u16,
}

impl DeliveryContract {
    fn valid(&self) -> bool {
        is_valid_id(&self.id) && self.version != 0
    }

    pub(super) fn validate_receivers(
        contracts: &[Self],
        api: Option<&str>,
    ) -> Result<(), &'static str> {
        if contracts.is_empty() {
            return Ok(());
        }
        if api
            .and_then(ApiVersion::parse)
            .is_none_or(|v| !v.supports(DEPENDENCY_API))
            || contracts.len() > MAX_DECLARATIONS
        {
            return Err("delivery contracts require API 0.1.7 and at most 8 declarations");
        }
        let mut seen = BTreeSet::new();
        for c in contracts {
            if !c.valid() || !seen.insert((c.id.to_ascii_lowercase(), c.version)) {
                return Err("invalid or duplicate delivery contract");
            }
        }
        Ok(())
    }
}

// Optional fields may be omitted. An explicit null is not a source, label or contract.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginDependency {
    pub id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub github_spec: Option<String>,
    pub min_version: String,
    pub feature: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub feature_en: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub contract: Option<DeliveryContract>,
}

fn unpinned_repository(source: &str) -> bool {
    let Some((owner, repo)) = source.split_once('/') else {
        return false;
    };
    (1..=39).contains(&owner.len())
        && !owner.starts_with('-')
        && !owner.ends_with('-')
        && !owner.contains("--")
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && (1..=100).contains(&repo.len())
        && !matches!(repo, "." | "..")
        && !repo.to_ascii_lowercase().ends_with(".git")
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}

impl PluginDependency {
    pub fn display_feature(&self, prefer_en: bool) -> &str {
        if prefer_en {
            self.feature_en.as_deref().unwrap_or(&self.feature)
        } else {
            &self.feature
        }
    }

    /// Shared by manifest loading and the read-only directory parser.
    pub fn validate_all(
        parent: &str,
        items: &[Self],
        api: Option<&str>,
    ) -> Result<(), &'static str> {
        if items.is_empty() {
            return Ok(());
        }
        if api
            .and_then(ApiVersion::parse)
            .is_none_or(|v| !v.supports(DEPENDENCY_API))
            || items.len() > MAX_DECLARATIONS
        {
            return Err("dependencies require API 0.1.7 and at most 8 declarations");
        }
        let mut seen = BTreeSet::from([parent.to_ascii_lowercase()]);
        for dep in items {
            if !is_valid_id(&dep.id) || !seen.insert(dep.id.to_ascii_lowercase()) {
                return Err("invalid, duplicate or self dependency");
            }
            let valid = match dep.github_spec.as_deref() {
                None => is_reserved_official_id(&dep.id),
                Some(repo) => !is_reserved_official_id(&dep.id) && unpinned_repository(repo),
            };
            if !valid {
                return Err("expected unpinned owner/repo for community dependencies only");
            }
            if ApiVersion::parse(&dep.min_version).is_none() {
                return Err("invalid dependency minimum version");
            }
            for label in std::iter::once(&dep.feature).chain(&dep.feature_en) {
                if label.trim().is_empty() {
                    return Err("empty dependency feature");
                }
                validate_single_line(label, 120)?;
            }
            if dep.contract.as_ref().is_some_and(|c| !c.valid()) {
                return Err("invalid dependency contract");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dependency() -> PluginDependency {
        serde_json::from_value(json!({"id":"vendor.study","github_spec":"Vendor/study",
            "min_version":"1.0.0","feature":"记到笔记","feature_en":"Save to notes",
            "contract":{"id":"notes.append","version":1}}))
        .unwrap()
    }

    fn valid(items: &[PluginDependency]) -> bool {
        PluginDependency::validate_all("vendor.minutes", items, Some("0.1.7")).is_ok()
    }

    #[test]
    fn ids_sources_and_boundaries() {
        let mut dep = dependency();
        assert_eq!(dep.display_feature(true), "Save to notes");
        assert!(valid(&[dep.clone()]));
        assert!(!valid(&[
            dep.clone(),
            PluginDependency {
                id: "VENDOR.STUDY".into(),
                ..dep.clone()
            }
        ]));
        let many: Vec<_> = (0..9)
            .map(|i| PluginDependency {
                id: format!("plugin.p{i}"),
                ..dep.clone()
            })
            .collect();
        assert!(valid(&many[..8]));
        assert!(!valid(&many));
        for id in ["Vendor.Minutes", "iris.guides", "NUL.txt"] {
            assert!(!valid(&[PluginDependency {
                id: id.into(),
                ..dep.clone()
            }]));
        }
        for source in [
            "a/b#v1",
            "a/b@v1",
            "a/b.git",
            "a/..",
            "github:a/b",
            "a/b/c",
            "a--b/c",
            "https://a/b",
            "bad-/b",
        ] {
            dep.github_spec = Some(source.into());
            assert!(!valid(std::slice::from_ref(&dep)));
        }
        dep.github_spec = None;
        assert!(!valid(std::slice::from_ref(&dep)));
        dep.id = "iris.guides".into();
        assert!(valid(&[dep]));
    }

    #[test]
    fn invalid_text_versions_contracts_and_unknown_fields() {
        for (key, val) in [
            ("feature", json!("x\n")),
            ("feature_en", json!("\u{202e}")),
            ("feature", json!("x".repeat(121))),
            ("min_version", json!("1.00.2")),
            ("min_version", json!(">=1.2.3")),
            ("required", json!(true)),
            ("contract", json!({"id":"foo","version":0})),
            ("contract", json!(null)),
            ("contract", json!({"id":"x","version":1,"send":true})),
        ] {
            let mut raw = serde_json::to_value(dependency()).unwrap();
            raw[key] = val;
            if let Ok(dep) = serde_json::from_value(raw) {
                assert!(!valid(&[dep]), "{key}");
            }
        }
    }
}
