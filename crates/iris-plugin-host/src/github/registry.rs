//! Read-only community plugin & theme directory index (`registry.json`) schema,
//! bounded JSON + Unicode bidi validation, and trusted GitHub CDN fetcher.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use iris_api::is_valid_id;
use iris_api::v2::{Capability, PluginDependency};
use iris_base::net::http_client::{NetworkScope, Request, open_stream, read_bounded};
use iris_base::rt::CancelToken;
use iris_core::bounded_json::{self, BoundedJsonError};
use iris_core::locale::UiLocale;
use iris_core::semver::parse_semver;
use serde::{Deserialize, Serialize};
use url::Url;

use super::spec::GithubPluginSpec;

/// Active UI locale used when formatting background registry fetch errors (`0 = En`, `1 = ZhHans`).
static REGISTRY_ERROR_LOCALE: AtomicU8 = AtomicU8::new(0);

/// Canonical read-only GitHub raw CDN URL for the Iris community plugin & theme directory.
pub const DEFAULT_PLUGIN_REGISTRY_URL: &str =
    "https://raw.githubusercontent.com/iris-plugins/.github/main/registry.json";

/// Maximum accepted byte size for `registry.json` (`512 KiB`).
pub const MAX_REGISTRY_BYTES: usize = 512 * 1024;

/// Maximum directory entries accepted in a single `registry.json` document.
pub const MAX_REGISTRY_ENTRIES: usize = 256;

const REGISTRY_SCHEMA_VERSION: u32 = 2;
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

/// Top-level read-only community plugin & theme directory document (`schema_version = 2`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginRegistry {
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    pub entries: Vec<RegistryEntry>,
}

impl PluginRegistry {
    /// Sets the active UI locale used for background Discover directory fetch errors.
    pub fn set_error_locale(locale: UiLocale) {
        REGISTRY_ERROR_LOCALE.store(
            match locale {
                UiLocale::En => 0,
                UiLocale::ZhHans => 1,
            },
            Ordering::Relaxed,
        );
    }

    pub(super) fn error_locale() -> UiLocale {
        match REGISTRY_ERROR_LOCALE.load(Ordering::Relaxed) {
            1 => UiLocale::ZhHans,
            _ => UiLocale::En,
        }
    }

    /// Validates and parses a read-only community registry JSON document with errors localized for `locale`.
    pub fn parse_json_for(bytes: &[u8], locale: UiLocale) -> Result<Self, String> {
        parse_registry_json_for(bytes, locale)
    }
}

pub(crate) fn error_locale() -> UiLocale {
    PluginRegistry::error_locale()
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions_hint: Vec<Capability>,
    /// Display only. Never used as the source of an installation or approval.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<PluginDependency>,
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

    /// Evaluates compatibility between this entry's declared `api_version` (if any) and the host's
    /// plugin interface version.
    pub fn api_compatibility(&self) -> iris_api::ApiCompatibility {
        iris_api::check_api_compatibility(self.api_version.as_deref(), iris_api::PLUGIN_API_VERSION)
    }

    /// Extracts the normalized GitHub repository owner from `github_spec`.
    pub fn github_owner(&self) -> Option<String> {
        GithubPluginSpec::parse_for(&self.github_spec, UiLocale::En)
            .ok()
            .map(|spec| spec.owner)
    }
}

fn validate_text_field(
    field: &str,
    raw: &str,
    max_bytes: usize,
    locale: UiLocale,
) -> Result<String, String> {
    if raw
        .chars()
        .any(|c| c.is_control() || iris_api::is_bidi_control(c))
    {
        return Err(match locale {
            UiLocale::ZhHans => format!("目录字段 `{field}` 包含不允许的控制或双向格式字符"),
            UiLocale::En => {
                format!("directory field `{field}` contains disallowed control or bidi characters")
            }
        });
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(match locale {
            UiLocale::ZhHans => format!("目录字段 `{field}` 不能为空"),
            UiLocale::En => format!("directory field `{field}` must not be empty"),
        });
    }
    if trimmed.len() > max_bytes {
        return Err(match locale {
            UiLocale::ZhHans => format!("目录字段 `{field}` 超过 {max_bytes} 字节上限"),
            UiLocale::En => format!("directory field `{field}` exceeds {max_bytes} byte limit"),
        });
    }
    Ok(trimmed.to_owned())
}

fn validate_optional_text(
    field: &str,
    raw: Option<String>,
    max_bytes: usize,
    locale: UiLocale,
) -> Result<Option<String>, String> {
    match raw {
        Some(text) => Ok(Some(validate_text_field(field, &text, max_bytes, locale)?)),
        None => Ok(None),
    }
}

fn validate_homepage(raw: Option<String>, locale: UiLocale) -> Result<Option<String>, String> {
    let Some(text) = raw else {
        return Ok(None);
    };
    let clean = validate_text_field("homepage", &text, 512, locale)?;
    let url = Url::parse(&clean).map_err(|_| {
        locale
            .pick("主页链接 URL 无效", "invalid homepage URL")
            .to_owned()
    })?;
    if url.scheme() != "https" {
        return Err(locale
            .pick("主页链接必须使用 HTTPS", "homepage URL must use HTTPS")
            .into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(locale
            .pick(
                "主页链接不允许包含凭据信息",
                "homepage URL must not contain credentials",
            )
            .into());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(locale
            .pick("主页链接缺少主机名", "homepage URL is missing a host")
            .into());
    }
    Ok(Some(clean))
}

/// Validates and parses a read-only community [`PluginRegistry`] JSON document.
pub fn parse_registry_json(bytes: &[u8]) -> Result<PluginRegistry, String> {
    parse_registry_json_for(bytes, UiLocale::En)
}

fn parse_registry_json_for(bytes: &[u8], locale: UiLocale) -> Result<PluginRegistry, String> {
    let mut doc: PluginRegistry =
        bounded_json::decode(bytes, MAX_REGISTRY_BYTES).map_err(|err| match err {
            BoundedJsonError::QuotaExceeded => match locale {
                UiLocale::ZhHans => format!("插件目录体积超过 {MAX_REGISTRY_BYTES} 字节上限"),
                UiLocale::En => format!("registry exceeds {MAX_REGISTRY_BYTES} byte limit"),
            },
            BoundedJsonError::Invalid => locale
                .pick(
                    "插件目录 JSON 格式无效或损坏",
                    "invalid or malformed registry JSON",
                )
                .to_owned(),
        })?;

    if doc.schema_version != REGISTRY_SCHEMA_VERSION {
        return Err(match locale {
            UiLocale::ZhHans => format!(
                "不支持的插件目录版本（schema_version = {}）",
                doc.schema_version
            ),
            UiLocale::En => format!("unsupported registry schema_version {}", doc.schema_version),
        });
    }
    doc.updated_at = validate_optional_text("updated_at", doc.updated_at, 64, locale)?;
    if doc.entries.len() > MAX_REGISTRY_ENTRIES {
        return Err(match locale {
            UiLocale::ZhHans => format!(
                "插件目录条目数量（{}）超过 {MAX_REGISTRY_ENTRIES} 上限",
                doc.entries.len()
            ),
            UiLocale::En => format!(
                "registry entry count {} exceeds limit {MAX_REGISTRY_ENTRIES}",
                doc.entries.len()
            ),
        });
    }

    let mut seen_ids = BTreeSet::new();
    let mut validated = Vec::with_capacity(doc.entries.len());
    for entry in doc.entries {
        let id = validate_text_field("id", &entry.id, 64, locale)?;
        if !is_valid_id(&id) {
            return Err(match locale {
                UiLocale::ZhHans => format!("插件目录包含无效的插件 ID `{id}`"),
                UiLocale::En => format!("invalid plugin id `{id}` in registry"),
            });
        }
        if id.to_ascii_lowercase().starts_with("iris.") {
            return Err(match locale {
                UiLocale::ZhHans => format!("社区目录不允许声明官方保留 ID `{id}`"),
                UiLocale::En => {
                    format!("community registry cannot advertise reserved `iris.*` id `{id}`")
                }
            });
        }
        let github_spec = validate_text_field("github_spec", &entry.github_spec, 512, locale)?;
        GithubPluginSpec::parse_for(&github_spec, locale).map_err(|e| match locale {
            UiLocale::ZhHans => format!("目录条目 `{id}` 的 GitHub 地址无效：{e}"),
            UiLocale::En => format!("entry `{id}` has invalid github_spec: {e}"),
        })?;
        // Installation records are named `{plugin_id}.json` and must behave identically
        // on case-sensitive and case-insensitive filesystems. Treat IDs that differ only
        // by ASCII case as the same directory entry before exposing either one to the UI.
        let id_key = id.to_ascii_lowercase();
        if !seen_ids.insert(id_key) {
            return Err(match locale {
                UiLocale::ZhHans => format!("插件目录包含重复的插件 ID `{id}`"),
                UiLocale::En => format!("duplicate plugin id `{id}` in registry"),
            });
        }

        let name = validate_text_field("name", &entry.name, 80, locale)?;
        let name_en = validate_optional_text("name_en", entry.name_en, 80, locale)?;
        let summary = validate_text_field("summary", &entry.summary, 280, locale)?;
        let summary_en = validate_optional_text("summary_en", entry.summary_en, 280, locale)?;
        let author = validate_optional_text("author", entry.author, 64, locale)?;

        if entry.tags.len() > 8 {
            return Err(match locale {
                UiLocale::ZhHans => format!("目录条目 `{id}` 的标签数量超过 8 个上限"),
                UiLocale::En => format!("entry `{id}` has more than 8 tags"),
            });
        }
        let mut tags = Vec::with_capacity(entry.tags.len());
        for raw_tag in entry.tags {
            let tag = validate_text_field("tags", &raw_tag, 32, locale)?;
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }

        let homepage = validate_homepage(entry.homepage, locale)?;
        let min_iris_version =
            validate_optional_text("min_iris_version", entry.min_iris_version, 32, locale)?;
        if let Some(ref min_ver) = min_iris_version
            && parse_semver(min_ver).is_none()
        {
            return Err(match locale {
                UiLocale::ZhHans => format!("目录条目 `{id}` 的最低版本要求 `{min_ver}` 无效"),
                UiLocale::En => format!("entry `{id}` has invalid min_iris_version `{min_ver}`"),
            });
        }
        let api_version = validate_optional_text("api_version", entry.api_version, 32, locale)?;
        let Some(api_version) = api_version else {
            return Err(match locale {
                UiLocale::ZhHans => format!("目录条目 `{id}` 缺少必填插件接口版本 api_version"),
                UiLocale::En => format!("entry `{id}` is missing required api_version"),
            });
        };
        if iris_api::ApiVersion::parse(&api_version).is_none() {
            return Err(match locale {
                UiLocale::ZhHans => format!("目录条目 `{id}` 的插件接口版本 `{api_version}` 无效"),
                UiLocale::En => format!("entry `{id}` has invalid api_version `{api_version}`"),
            });
        }

        PluginDependency::validate_all(&id, &entry.dependencies, Some(&api_version)).map_err(
            |reason| match locale {
                UiLocale::ZhHans => format!("目录条目 `{id}` 的可选依赖无效"),
                UiLocale::En => format!("invalid dependencies for `{id}`: {reason}"),
            },
        )?;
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
            api_version: Some(api_version),
            permissions_hint,
            dependencies: entry.dependencies,
        });
    }

    Ok(PluginRegistry {
        schema_version: doc.schema_version,
        updated_at: doc.updated_at,
        entries: validated,
    })
}

#[cfg(test)]
pub(super) fn parse_trusted_registry_url(
    raw: &str,
    allow_loopback_http: bool,
) -> Result<Url, String> {
    parse_trusted_registry_url_for(raw, allow_loopback_http, UiLocale::En)
}

fn parse_trusted_registry_url_for(
    raw: &str,
    allow_loopback_http: bool,
    locale: UiLocale,
) -> Result<Url, String> {
    super::parse_trusted_https_url(raw, ALLOWED_REGISTRY_HOSTS, allow_loopback_http).map_err(
        |err| match err {
            super::TrustedUrlError::InvalidUrl => match locale {
                UiLocale::ZhHans => format!("无效的插件目录地址：{raw}"),
                UiLocale::En => format!("invalid registry URL: {raw}"),
            },
            super::TrustedUrlError::HasCredentials => locale
                .pick(
                    "插件目录地址不允许包含凭据信息",
                    "registry URL must not contain credentials",
                )
                .into(),
            super::TrustedUrlError::MissingHost => locale
                .pick("插件目录地址缺少主机名", "registry URL is missing a host")
                .into(),
            super::TrustedUrlError::InsecureScheme(scheme) => match locale {
                UiLocale::ZhHans => {
                    format!("插件目录地址必须使用 HTTPS（当前协议：`{scheme}`）")
                }
                UiLocale::En => format!("registry URL must use HTTPS (got `{scheme}`)"),
            },
            super::TrustedUrlError::UntrustedHost(host) => match locale {
                UiLocale::ZhHans => format!("不受信任的插件目录域名：{host}"),
                UiLocale::En => format!("untrusted registry host: {host}"),
            },
        },
    )
}

/// Fetches and validates a read-only community [`PluginRegistry`] over HTTPS from trusted
/// GitHub CDN hosts (or loopback HTTP when `allow_loopback_http` is enabled in tests).
pub(super) fn fetch_plugin_registry(
    raw_url: &str,
    allow_loopback_http: bool,
    cancel: &CancelToken,
) -> Result<PluginRegistry, String> {
    let locale = PluginRegistry::error_locale();
    let url = parse_trusted_registry_url_for(raw_url, allow_loopback_http, locale)?;
    let scope = NetworkScope::new(url.clone()).with_url_check(move |hop| {
        parse_trusted_registry_url_for(hop.as_str(), allow_loopback_http, locale)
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
    .map_err(|e| match locale {
        UiLocale::ZhHans => format!("拉取社区插件目录失败：{e:#}"),
        UiLocale::En => format!("failed to fetch community plugin registry: {e:#}"),
    })?;

    if stream.status != 200 {
        return Err(match locale {
            UiLocale::ZhHans => format!("社区插件目录返回异常状态 HTTP {}", stream.status),
            UiLocale::En => format!("community plugin registry returned HTTP {}", stream.status),
        });
    }
    let bytes =
        read_bounded(&mut stream, MAX_REGISTRY_BYTES, false, cancel, deadline).map_err(|e| {
            match locale {
                UiLocale::ZhHans => format!("读取社区插件目录内容失败：{e}"),
                UiLocale::En => format!("failed to read community plugin registry: {e}"),
            }
        })?;
    parse_registry_json_for(&bytes, locale)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::Path;
    use std::thread;

    use iris_base::rt::CancelToken;

    use super::{
        DEFAULT_PLUGIN_REGISTRY_URL, MAX_REGISTRY_BYTES, RegistryKind, fetch_plugin_registry,
        parse_registry_json, parse_trusted_registry_url,
    };
    use iris_api::{ApiCompatibility, ApiVersion, PLUGIN_API_VERSION};

    #[test]
    fn directory_requires_schema_two_and_validates_display_only_dependencies() {
        let mut doc = serde_json::json!({"schema_version":2,"entries":[{
            "id":"vendor.demo","name":"Demo","summary":"An example","kind":"tool",
            "github_spec":"author/demo","api_version":"0.1.7",
            "dependencies":[{"id":"other.notes","github_spec":"author/notes",
                "feature":"笔记","feature_en":"Notes","min_version":"0.1.0"}]
        }]});
        let parse =
            |doc: &serde_json::Value| parse_registry_json(&serde_json::to_vec(doc).unwrap());
        let reg = parse(&doc).unwrap();
        assert_eq!(
            reg.entries[0].dependencies[0].display_feature(true),
            "Notes"
        );
        doc["schema_version"] = 1.into();
        assert!(parse(&doc).is_err());
        doc["schema_version"] = 2.into();
        doc["entries"][0]["dependencies"][0]["id"] = "VENDOR.demo".into();
        assert!(parse(&doc).is_err());
    }

    #[test]
    fn canonical_examples_registry_json_parses_and_validates_cleanly() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/registry.json");
        let bytes = std::fs::read(&path).expect("read examples/registry.json");
        let reg = parse_registry_json(&bytes).expect("valid canonical registry");
        assert_eq!(reg.schema_version, 2);
        assert_eq!(reg.entries.len(), 5);
        assert_eq!(
            reg.entries
                .iter()
                .filter(|e| e.kind == RegistryKind::Theme)
                .count(),
            1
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
                .all(|e| e.api_compatibility().is_compatible())
        );
        assert!(
            reg.entries
                .iter()
                .all(|e| e.is_compatible_with_host(env!("CARGO_PKG_VERSION")))
        );
        assert!(
            reg.entries
                .iter()
                .all(|e| !e.is_compatible_with_host("0.0.42"))
        );
    }

    #[test]
    fn parse_registry_keeps_any_github_owner_and_checks_api_version() {
        let mixed = format!(
            r#"{{
                "schema_version": 2,
                "entries": [
                    {{"id":"third.party","name":"Third","summary":"Third-party repo","kind":"tool","github_spec":"Alpenl/iris-plugin-third","api_version":"{PLUGIN_API_VERSION}"}},
                    {{"id":"community.ok","name":"OK","summary":"Org plugin","kind":"tool","github_spec":"IRIS-PLUGINS/iris-plugin-ok","api_version":"{PLUGIN_API_VERSION}","min_iris_version":"2.10.0"}},
                    {{"id":"community.old","name":"Old","summary":"Old API","kind":"tool","github_spec":"iris-plugins/iris-plugin-old","api_version":"0.0.1","min_iris_version":"2.0.0"}},
                    {{"id":"community.future","name":"Future","summary":"New API","kind":"tool","github_spec":"iris-plugins/iris-plugin-future","api_version":"9.0.0","min_iris_version":"2.0.0"}}
                ]
            }}"#
        );
        // Listing is curated by reviewing `registry.json` itself; a directory install goes
        // through the same digest check and permission review as a manual `owner/repo` one.
        let reg = parse_registry_json(mixed.as_bytes()).expect("entries from any owner are listed");
        assert_eq!(reg.entries.len(), 4);
        assert_eq!(reg.entries[0].id, "third.party");
        assert_eq!(reg.entries[0].github_owner().as_deref(), Some("Alpenl"));
        assert_eq!(
            reg.entries[0].api_compatibility(),
            ApiCompatibility::Compatible
        );
        // Either gate can reject a directory entry even when the other is satisfied.
        assert_eq!(reg.entries[1].id, "community.ok");
        assert!(!reg.entries[1].is_compatible_with_host("2.9.0"));
        assert!(reg.entries[1].is_compatible_with_host("2.10.0"));
        assert_eq!(
            reg.entries[1].api_compatibility(),
            ApiCompatibility::Compatible
        );
        assert_eq!(reg.entries[2].id, "community.old");
        assert_eq!(
            reg.entries[2].api_compatibility(),
            ApiCompatibility::PluginTooOld {
                plugin: ApiVersion::parse("0.0.1").unwrap(),
                host: ApiVersion::parse(PLUGIN_API_VERSION).unwrap(),
            }
        );
        assert_eq!(reg.entries[3].id, "community.future");
        assert!(reg.entries[3].is_compatible_with_host("2.9.0"));
        assert_eq!(
            reg.entries[3].api_compatibility(),
            ApiCompatibility::HostTooOld {
                plugin: ApiVersion::parse("9.0.0").unwrap(),
                host: ApiVersion::parse(PLUGIN_API_VERSION).unwrap(),
            }
        );

        let invalid_api = br#"{"schema_version":2,"entries":[{"id":"community.badapi","name":"BadApi","summary":"Desc","kind":"tool","github_spec":"iris-plugins/demo","api_version":"not-semver"}]}"#;
        assert!(parse_registry_json(invalid_api).is_err());
        let missing_api = br#"{"schema_version":2,"entries":[{"id":"community.missing","name":"Missing","summary":"Desc","kind":"tool","github_spec":"iris-plugins/demo"}]}"#;
        assert!(parse_registry_json(missing_api).is_err());
    }

    #[test]
    fn parse_registry_rejects_reserved_ids_bad_specs_oversize_duplicates_and_bidi() {
        // Reserved iris.* ID
        let reserved = br#"{"schema_version":2,"entries":[{"id":"iris.fake","name":"Fake","summary":"Nope","kind":"tool","github_spec":"iris-plugins/fake"}]}"#;
        assert!(parse_registry_json(reserved).is_err());

        // Invalid github_spec
        let bad_spec = br#"{"schema_version":2,"entries":[{"id":"acme.bad","name":"Bad","summary":"Nope","kind":"tool","github_spec":"https://evil.example/a.irisplugin"}]}"#;
        assert!(parse_registry_json(bad_spec).is_err());

        // Oversize > 512 KiB
        let big = vec![b' '; MAX_REGISTRY_BYTES + 1];
        assert!(parse_registry_json(&big).is_err());

        // Duplicate JSON keys
        let dup_key = br#"{"schema_version":2,"schema_version":2,"entries":[]}"#;
        assert!(parse_registry_json(dup_key).is_err());

        // Unknown field
        let unknown = br#"{"schema_version":2,"extra":true,"entries":[]}"#;
        assert!(parse_registry_json(unknown).is_err());

        // IDs map to case-insensitive installation record filenames on macOS/Windows.
        let case_collision = br#"{"schema_version":2,"entries":[{"id":"acme.demo","name":"One","summary":"Desc","kind":"tool","github_spec":"acme/one"},{"id":"ACME.DEMO","name":"Two","summary":"Desc","kind":"tool","github_spec":"acme/two"}]}"#;
        assert!(parse_registry_json(case_collision).is_err());

        // Unicode bidi override
        let bidi = "{\"schema_version\":2,\"entries\":[{\"id\":\"acme.bidi\",\"name\":\"Hi\\u202e\",\"summary\":\"Desc\",\"kind\":\"tool\",\"github_spec\":\"iris-plugins/demo\"}]}";
        assert!(parse_registry_json(bidi.as_bytes()).is_err());

        // Non-HTTPS homepage
        let http_home = br#"{"schema_version":2,"entries":[{"id":"acme.h","name":"H","summary":"Desc","kind":"tool","github_spec":"iris-plugins/demo","homepage":"http://example.com"}]}"#;
        assert!(parse_registry_json(http_home).is_err());

        // Untrusted / non-HTTPS registry URLs
        assert!(parse_trusted_registry_url("https://evil.example/registry.json", false).is_err());
        assert!(
            parse_trusted_registry_url("http://raw.githubusercontent.com/a/b/main/r.json", false)
                .is_err()
        );
        assert!(parse_trusted_registry_url("http://127.0.0.1:8080/registry.json", false).is_err());
        assert!(parse_trusted_registry_url(DEFAULT_PLUGIN_REGISTRY_URL, false).is_ok());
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
        assert_eq!(reg.entries.len(), 5);
        server.join().unwrap();
    }
}
