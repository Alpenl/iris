//! Read-only community plugin & theme directory index (`registry.json`) schema,
//! bounded JSON + Unicode bidi validation, and trusted GitHub CDN fetcher.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use iris_api::is_valid_id;
use iris_api::v2::Capability;
use iris_base::net::http_client::{NetworkScope, Request, open_stream, read_bounded};
use iris_base::rt::CancelToken;
use iris_core::bounded_json::{self, BoundedJsonError};
use iris_core::semver::parse_semver;
use serde::{Deserialize, Serialize};
use url::Url;

use super::spec::parse_github_plugin_spec;

/// Canonical read-only GitHub raw CDN URL for the Iris community plugin & theme directory.
pub const DEFAULT_PLUGIN_REGISTRY_URL: &str =
    "https://raw.githubusercontent.com/Alpenl/iris/main/examples/registry.json";

/// Maximum accepted byte size for `registry.json` (`512 KiB`).
pub const MAX_REGISTRY_BYTES: usize = 512 * 1024;

/// Maximum directory entries accepted in a single `registry.json` document.
pub const MAX_REGISTRY_ENTRIES: usize = 256;

const REGISTRY_SCHEMA_VERSION: u32 = 1;
const REGISTRY_TIMEOUT: Duration = Duration::from_secs(20);

const ALLOWED_REGISTRY_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "raw.githubusercontent.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// High-level category of a community directory entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryKind {
    Theme,
    Source,
    Tool,
}

impl RegistryKind {
    pub const ALL: [Self; 3] = [Self::Theme, Self::Source, Self::Tool];
}

/// Top-level read-only community plugin & theme directory document (`schema_version = 1`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginRegistry {
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    pub entries: Vec<RegistryEntry>,
}

/// Single plugin or declarative theme pack advertised in [`PluginRegistry`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryEntry {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_en: Option<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_en: Option<String>,
    pub kind: RegistryKind,
    pub github_spec: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_iris_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions_hint: Vec<Capability>,
}

impl RegistryEntry {
    pub fn display_name(&self, prefer_en: bool) -> &str {
        if prefer_en {
            self.name_en.as_deref().unwrap_or(&self.name)
        } else {
            &self.name
        }
    }

    pub fn display_summary(&self, prefer_en: bool) -> &str {
        if prefer_en {
            self.summary_en.as_deref().unwrap_or(&self.summary)
        } else {
            &self.summary
        }
    }

    /// Returns `true` when `host_version` satisfies `self.min_iris_version` (or when unset).
    pub fn is_compatible_with_host(&self, host_version: &str) -> bool {
        let Some(min_ver) = self.min_iris_version.as_deref() else {
            return true;
        };
        let (Some(host), Some(min)) = (parse_semver(host_version), parse_semver(min_ver)) else {
            return false;
        };
        host >= min
    }
}

fn is_bidi_format(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn validate_text_field(field: &str, raw: &str, max_bytes: usize) -> Result<String, String> {
    if raw.chars().any(|c| c.is_control() || is_bidi_format(c)) {
        return Err(format!(
            "directory field `{field}` contains disallowed control or bidi characters"
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("directory field `{field}` must not be empty"));
    }
    if trimmed.len() > max_bytes {
        return Err(format!(
            "directory field `{field}` exceeds {max_bytes} byte limit"
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_optional_text(
    field: &str,
    raw: Option<String>,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    match raw {
        Some(text) => Ok(Some(validate_text_field(field, &text, max_bytes)?)),
        None => Ok(None),
    }
}

fn validate_homepage(raw: Option<String>) -> Result<Option<String>, String> {
    let Some(text) = raw else {
        return Ok(None);
    };
    let clean = validate_text_field("homepage", &text, 512)?;
    let url = Url::parse(&clean).map_err(|_| "invalid homepage URL".to_owned())?;
    if url.scheme() != "https" {
        return Err("homepage URL must use HTTPS".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("homepage URL must not contain credentials".into());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("homepage URL is missing a host".into());
    }
    Ok(Some(clean))
}

/// Validates and parses a read-only community [`PluginRegistry`] JSON document.
pub fn parse_registry_json(bytes: &[u8]) -> Result<PluginRegistry, String> {
    let mut doc: PluginRegistry =
        bounded_json::decode(bytes, MAX_REGISTRY_BYTES).map_err(|err| match err {
            BoundedJsonError::QuotaExceeded => {
                format!("registry exceeds {MAX_REGISTRY_BYTES} byte limit")
            }
            BoundedJsonError::Invalid => "invalid or malformed registry JSON".to_owned(),
        })?;

    if doc.schema_version != REGISTRY_SCHEMA_VERSION {
        return Err(format!(
            "unsupported registry schema_version {}",
            doc.schema_version
        ));
    }
    doc.updated_at = validate_optional_text("updated_at", doc.updated_at, 64)?;
    if doc.entries.len() > MAX_REGISTRY_ENTRIES {
        return Err(format!(
            "registry entry count {} exceeds limit {MAX_REGISTRY_ENTRIES}",
            doc.entries.len()
        ));
    }

    let mut seen_ids = BTreeSet::new();
    let mut validated = Vec::with_capacity(doc.entries.len());
    for entry in doc.entries {
        let id = validate_text_field("id", &entry.id, 64)?;
        if !is_valid_id(&id) {
            return Err(format!("invalid plugin id `{id}` in registry"));
        }
        if id.to_ascii_lowercase().starts_with("iris.") {
            return Err(format!(
                "community registry cannot advertise reserved `iris.*` id `{id}`"
            ));
        }
        if !seen_ids.insert(id.clone()) {
            return Err(format!("duplicate plugin id `{id}` in registry"));
        }

        let name = validate_text_field("name", &entry.name, 80)?;
        let name_en = validate_optional_text("name_en", entry.name_en, 80)?;
        let summary = validate_text_field("summary", &entry.summary, 280)?;
        let summary_en = validate_optional_text("summary_en", entry.summary_en, 280)?;
        let github_spec = validate_text_field("github_spec", &entry.github_spec, 512)?;
        parse_github_plugin_spec(&github_spec)
            .map_err(|e| format!("entry `{id}` has invalid github_spec: {e}"))?;
        let author = validate_optional_text("author", entry.author, 64)?;

        if entry.tags.len() > 8 {
            return Err(format!("entry `{id}` has more than 8 tags"));
        }
        let mut tags = Vec::with_capacity(entry.tags.len());
        for raw_tag in entry.tags {
            let tag = validate_text_field("tags", &raw_tag, 32)?;
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }

        let homepage = validate_homepage(entry.homepage)?;
        let min_iris_version =
            validate_optional_text("min_iris_version", entry.min_iris_version, 32)?;
        if let Some(ref min_ver) = min_iris_version
            && parse_semver(min_ver).is_none()
        {
            return Err(format!(
                "entry `{id}` has invalid min_iris_version `{min_ver}`"
            ));
        }

        let mut permissions_hint = Vec::with_capacity(entry.permissions_hint.len());
        for cap in entry.permissions_hint {
            if !permissions_hint.contains(&cap) {
                permissions_hint.push(cap);
            }
        }

        validated.push(RegistryEntry {
            id,
            name,
            name_en,
            summary,
            summary_en,
            kind: entry.kind,
            github_spec,
            author,
            tags,
            homepage,
            min_iris_version,
            permissions_hint,
        });
    }

    Ok(PluginRegistry {
        schema_version: doc.schema_version,
        updated_at: doc.updated_at,
        entries: validated,
    })
}

pub(super) fn parse_trusted_registry_url(
    raw: &str,
    allow_loopback_http: bool,
) -> Result<Url, String> {
    let parsed = Url::parse(raw).map_err(|_| format!("invalid registry URL: {raw}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("registry URL must not contain credentials".into());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "registry URL is missing a host".to_owned())?;
    if allow_loopback_http
        && parsed.scheme() == "http"
        && (host == "127.0.0.1" || host == "localhost" || host == "[::1]")
    {
        return Ok(parsed);
    }
    if parsed.scheme() != "https" {
        return Err(format!(
            "registry URL must use HTTPS (got `{}`)",
            parsed.scheme()
        ));
    }
    let trusted = ALLOWED_REGISTRY_HOSTS
        .iter()
        .any(|allowed| host.eq_ignore_ascii_case(allowed));
    if !trusted {
        return Err(format!("untrusted registry host: {host}"));
    }
    Ok(parsed)
}

/// Fetches and validates a read-only community [`PluginRegistry`] over HTTPS from trusted
/// GitHub CDN hosts (or loopback HTTP when `allow_loopback_http` is enabled in tests).
pub(super) fn fetch_plugin_registry(
    raw_url: &str,
    allow_loopback_http: bool,
    cancel: &CancelToken,
) -> Result<PluginRegistry, String> {
    let url = parse_trusted_registry_url(raw_url, allow_loopback_http)?;
    let scope = NetworkScope::new(url.clone()).with_url_check(move |hop| {
        parse_trusted_registry_url(hop.as_str(), allow_loopback_http)
            .map(|_| ())
            .map_err(anyhow::Error::msg)
    });
    let deadline = Instant::now() + REGISTRY_TIMEOUT;
    let headers = BTreeMap::new();
    let mut stream = open_stream(
        Request {
            method: "GET",
            url,
            headers: &headers,
            body: None,
            range: None,
        },
        &scope,
        cancel,
        Some(deadline),
    )
    .map_err(|e| format!("failed to fetch community plugin registry: {e:#}"))?;

    if stream.status != 200 {
        return Err(format!(
            "community plugin registry returned HTTP {}",
            stream.status
        ));
    }
    let bytes = read_bounded(&mut stream, MAX_REGISTRY_BYTES, false, cancel, deadline)
        .map_err(|e| format!("failed to read community plugin registry: {e}"))?;
    parse_registry_json(&bytes)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::Path;
    use std::thread;

    use iris_base::rt::CancelToken;

    use super::{
        MAX_REGISTRY_BYTES, RegistryKind, fetch_plugin_registry, parse_registry_json,
        parse_trusted_registry_url,
    };

    #[test]
    fn canonical_examples_registry_json_parses_and_validates_cleanly() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/registry.json");
        let bytes = std::fs::read(&path).expect("read examples/registry.json");
        let reg = parse_registry_json(&bytes).expect("valid canonical registry");
        assert_eq!(reg.schema_version, 1);
        assert_eq!(reg.entries.len(), 9);
        assert_eq!(
            reg.entries
                .iter()
                .filter(|e| e.kind == RegistryKind::Theme)
                .count(),
            4
        );
        assert_eq!(
            reg.entries
                .iter()
                .filter(|e| e.kind == RegistryKind::Source)
                .count(),
            4
        );
        assert!(
            reg.entries
                .iter()
                .all(|e| e.is_compatible_with_host("0.0.11"))
        );
        assert!(
            reg.entries
                .iter()
                .all(|e| e.is_compatible_with_host("0.0.7"))
        );
        assert!(
            reg.entries
                .iter()
                .all(|e| !e.is_compatible_with_host("0.0.6"))
        );
    }

    #[test]
    fn parse_registry_rejects_reserved_ids_bad_specs_oversize_duplicates_and_bidi() {
        // Reserved iris.* ID
        let reserved = br#"{"schema_version":1,"entries":[{"id":"iris.fake","name":"Fake","summary":"Nope","kind":"tool","github_spec":"Alpenl/fake"}]}"#;
        assert!(parse_registry_json(reserved).is_err());

        // Invalid github_spec
        let bad_spec = br#"{"schema_version":1,"entries":[{"id":"acme.bad","name":"Bad","summary":"Nope","kind":"tool","github_spec":"https://evil.example/a.irisplugin"}]}"#;
        assert!(parse_registry_json(bad_spec).is_err());

        // Oversize > 512 KiB
        let big = vec![b' '; MAX_REGISTRY_BYTES + 1];
        assert!(parse_registry_json(&big).is_err());

        // Duplicate JSON keys
        let dup_key = br#"{"schema_version":1,"schema_version":1,"entries":[]}"#;
        assert!(parse_registry_json(dup_key).is_err());

        // Unknown field
        let unknown = br#"{"schema_version":1,"extra":true,"entries":[]}"#;
        assert!(parse_registry_json(unknown).is_err());

        // Unicode bidi override
        let bidi = "{\"schema_version\":1,\"entries\":[{\"id\":\"acme.bidi\",\"name\":\"Hi\\u202e\",\"summary\":\"Desc\",\"kind\":\"tool\",\"github_spec\":\"Alpenl/demo\"}]}";
        assert!(parse_registry_json(bidi.as_bytes()).is_err());

        // Non-HTTPS homepage
        let http_home = br#"{"schema_version":1,"entries":[{"id":"acme.h","name":"H","summary":"Desc","kind":"tool","github_spec":"Alpenl/demo","homepage":"http://example.com"}]}"#;
        assert!(parse_registry_json(http_home).is_err());

        // Untrusted / non-HTTPS registry URLs
        assert!(parse_trusted_registry_url("https://evil.example/registry.json", false).is_err());
        assert!(
            parse_trusted_registry_url("http://raw.githubusercontent.com/a/b/main/r.json", false)
                .is_err()
        );
        assert!(parse_trusted_registry_url("http://127.0.0.1:8080/registry.json", false).is_err());
        assert!(
            parse_trusted_registry_url(
                "https://raw.githubusercontent.com/Alpenl/iris/main/examples/registry.json",
                false
            )
            .is_ok()
        );
    }

    #[test]
    fn fetch_plugin_registry_reads_from_loopback_mock_server() {
        let payload = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/registry.json"),
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = payload.clone();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
        });

        let url = format!("http://{addr}/registry.json");
        let reg = fetch_plugin_registry(&url, true, &CancelToken::new()).expect("fetch ok");
        assert_eq!(reg.entries.len(), 9);
        server.join().unwrap();
    }
}
