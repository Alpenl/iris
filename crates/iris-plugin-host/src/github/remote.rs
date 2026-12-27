//! Dual-channel GitHub Release asset resolver (`SHA256SUMS` / `latest.json` CDN first,
//! `api.github.com` fallback) and streaming `SHA-256` verified `.irisplugin` downloader.

use std::collections::BTreeMap;
use std::io::Read;
use std::time::{Duration, Instant};

use iris_base::net::http_client::{HttpStream, NetworkScope, Request, open_stream, read_bounded};
use iris_base::rt::CancelToken;
use iris_core::semver::parse_semver;
use ring::digest::{Context as ShaContext, SHA256};
use serde::Deserialize;
use url::Url;

use super::spec::{
    GithubPluginSpec, GithubPluginTarget, infer_version_from_asset_name,
    is_safe_irisplugin_filename,
};
use crate::package::PACKAGE_LIMIT;

const META_MAX_BYTES: usize = 512 * 1024;
const META_TIMEOUT: Duration = Duration::from_secs(20);
pub(super) const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);

const ALLOWED_GITHUB_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

#[derive(Clone, Debug)]
pub(crate) struct ResolvedPluginRelease {
    pub owner: String,
    pub repo: String,
    pub release_tag: Option<String>,
    pub download_url: String,
    pub sha256: String,
    pub published_at: Option<jiff::Timestamp>,
}

#[derive(Deserialize)]
struct LatestPluginManifest {
    #[serde(default)]
    version: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    assets: Vec<LatestPluginAsset>,
}

#[derive(Deserialize)]
struct LatestPluginAsset {
    name: String,
    url: String,
    sha256: String,
}

#[derive(Deserialize)]
struct GithubReleaseDoc {
    tag_name: String,
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubReleaseAsset>,
}

#[derive(Deserialize)]
struct GithubReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Clone, Debug)]
struct CandidateEntry {
    name: String,
    url: String,
    sha256: String,
}

pub(crate) fn parse_trusted_github_url(
    raw: &str,
    allow_loopback_http: bool,
) -> Result<Url, String> {
    super::parse_trusted_https_url(raw, ALLOWED_GITHUB_HOSTS, allow_loopback_http).map_err(|err| {
        match err {
            super::TrustedUrlError::InvalidUrl => format!("Invalid GitHub download URL: {raw}"),
            super::TrustedUrlError::HasCredentials => {
                "Download URL must not contain credentials".into()
            }
            super::TrustedUrlError::MissingHost => "Download URL is missing a host".into(),
            super::TrustedUrlError::InsecureScheme(scheme) => {
                format!("Plugin downloads must use HTTPS (got: {scheme})")
            }
            super::TrustedUrlError::UntrustedHost(host) => {
                format!("Host is not in the trusted GitHub domain allowlist: {host}")
            }
        }
    })
}

pub(crate) fn resolve_github_plugin_release(
    spec: &GithubPluginSpec,
    expected_plugin_id: Option<&str>,
    web_base: &str,
    api_base: &str,
    allow_loopback_http: bool,
    cancel: &CancelToken,
) -> Result<ResolvedPluginRelease, String> {
    let tag_candidates = build_tag_candidates(&spec.target);
    let web_trimmed = web_base.trim_end_matches('/');
    let api_trimmed = api_base.trim_end_matches('/');

    // 1. Primary CDN path (`SHA256SUMS` / `SHA256SUMS.txt` / `latest.json` on `github.com`),
    // avoiding `api.github.com` 60 req/hr shared-IP rate limits.
    for tag_opt in &tag_candidates {
        if cancel.is_cancelled() {
            return Err("Request cancelled".into());
        }
        let dl_prefix = match tag_opt {
            None => format!(
                "{web_trimmed}/{}/{}/releases/latest/download",
                spec.owner, spec.repo
            ),
            Some(tag) => format!(
                "{web_trimmed}/{}/{}/releases/download/{tag}",
                spec.owner, spec.repo
            ),
        };
        if let Some(resolved) = try_resolve_via_cdn(
            spec,
            expected_plugin_id,
            tag_opt.as_deref(),
            &dl_prefix,
            allow_loopback_http,
            cancel,
        )? {
            return Ok(resolved);
        }
    }

    // 2. Fallback to GitHub Releases REST API (`api.github.com`).
    let mut last_api_err = None;
    for tag_opt in &tag_candidates {
        if cancel.is_cancelled() {
            return Err("Request cancelled".into());
        }
        let api_url = match tag_opt {
            None => format!(
                "{api_trimmed}/repos/{}/{}/releases/latest",
                spec.owner, spec.repo
            ),
            Some(tag) => format!(
                "{api_trimmed}/repos/{}/{}/releases/tags/{tag}",
                spec.owner, spec.repo
            ),
        };
        match try_resolve_via_github_api(
            spec,
            expected_plugin_id,
            &api_url,
            matches!(spec.target, GithubPluginTarget::Latest),
            allow_loopback_http,
            cancel,
        ) {
            Ok(Some(resolved)) => return Ok(resolved),
            Ok(None) => {}
            Err(_) if cancel.is_cancelled() => return Err("Request cancelled".into()),
            Err(err) => last_api_err = Some(err),
        }
    }

    Err(last_api_err.unwrap_or_else(|| {
        format!(
            "No .irisplugin package with a valid SHA-256 digest found in GitHub Releases for {}/{}",
            spec.owner, spec.repo
        )
    }))
}

fn canonical_semver(raw: &str) -> Option<String> {
    parse_semver(raw).map(|sv| format!("{}.{}.{}", sv.major, sv.minor, sv.patch))
}

fn build_tag_candidates(target: &GithubPluginTarget) -> Vec<Option<String>> {
    match target {
        GithubPluginTarget::Latest => vec![None],
        GithubPluginTarget::Tag(tag) => {
            if tag.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
                vec![Some(format!("v{tag}")), Some(tag.clone())]
            } else {
                vec![Some(tag.clone())]
            }
        }
    }
}

fn try_resolve_via_cdn(
    spec: &GithubPluginSpec,
    expected_plugin_id: Option<&str>,
    known_tag: Option<&str>,
    dl_prefix: &str,
    allow_loopback_http: bool,
    cancel: &CancelToken,
) -> Result<Option<ResolvedPluginRelease>, String> {
    for sums_name in ["SHA256SUMS", "SHA256SUMS.txt"] {
        if cancel.is_cancelled() {
            return Err("Request cancelled".into());
        }
        let sums_url = format!("{dl_prefix}/{sums_name}");
        let (status, bytes) = match fetch_small_bytes(&sums_url, false, allow_loopback_http, cancel)
        {
            Ok(res) => res,
            Err(_) if cancel.is_cancelled() => return Err("Request cancelled".into()),
            Err(_) => continue,
        };
        if status != 200 {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let sums = parse_sha256sums_entries(text);
        let candidates: Vec<CandidateEntry> = sums
            .into_iter()
            .filter(|(name, _)| is_safe_irisplugin_filename(name))
            .map(|(name, sha256)| CandidateEntry {
                url: format!("{dl_prefix}/{name}"),
                name,
                sha256,
            })
            .collect();
        if candidates.is_empty() {
            continue;
        }
        let chosen = select_plugin_candidate(
            &candidates,
            spec.asset_hint.as_deref(),
            expected_plugin_id,
            &spec.owner,
            &spec.repo,
        )?;
        let inferred_ver = infer_version_from_asset_name(&chosen.name)
            .map(|(_, v)| v)
            .or_else(|| known_tag.and_then(canonical_semver));
        let release_tag = known_tag
            .map(str::to_owned)
            .or_else(|| inferred_ver.as_ref().map(|v| format!("v{v}")));
        return Ok(Some(ResolvedPluginRelease {
            owner: spec.owner.clone(),
            repo: spec.repo.clone(),
            release_tag,
            download_url: chosen.url,
            sha256: chosen.sha256,
            published_at: None,
        }));
    }

    if cancel.is_cancelled() {
        return Err("Request cancelled".into());
    }
    let manifest_url = format!("{dl_prefix}/latest.json");
    match fetch_small_bytes(&manifest_url, false, allow_loopback_http, cancel) {
        Ok((200, bytes)) => {
            if let Ok(doc) = serde_json::from_slice::<LatestPluginManifest>(&bytes) {
                let mut candidates = Vec::new();
                for a in doc.assets {
                    if is_safe_irisplugin_filename(&a.name)
                        && let Some(sha) = normalize_sha256(&a.sha256)
                        && is_valid_latest_json_asset_url(
                            &a.url,
                            &spec.owner,
                            &spec.repo,
                            allow_loopback_http,
                        )
                    {
                        candidates.push(CandidateEntry {
                            name: a.name,
                            url: a.url,
                            sha256: sha,
                        });
                    }
                }
                if !candidates.is_empty() {
                    let chosen = select_plugin_candidate(
                        &candidates,
                        spec.asset_hint.as_deref(),
                        expected_plugin_id,
                        &spec.owner,
                        &spec.repo,
                    )?;
                    let inferred_version = canonical_semver(&doc.version)
                        .or_else(|| infer_version_from_asset_name(&chosen.name).map(|(_, v)| v));
                    let release_tag = (!doc.tag.trim().is_empty())
                        .then(|| doc.tag.trim().to_owned())
                        .or_else(|| known_tag.map(str::to_owned))
                        .or_else(|| inferred_version.map(|v| format!("v{v}")));
                    return Ok(Some(ResolvedPluginRelease {
                        owner: spec.owner.clone(),
                        repo: spec.repo.clone(),
                        release_tag,
                        download_url: chosen.url,
                        sha256: chosen.sha256,
                        published_at: None,
                    }));
                }
            }
        }
        Err(_) if cancel.is_cancelled() => return Err("Request cancelled".into()),
        _ => {}
    }

    Ok(None)
}

fn is_valid_latest_json_asset_url(
    raw_url: &str,
    owner: &str,
    repo: &str,
    allow_loopback_http: bool,
) -> bool {
    let Ok(parsed) = parse_trusted_github_url(raw_url, allow_loopback_http) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("github.com") {
        let mut segments = parsed.path_segments().into_iter().flatten();
        let Some(url_owner) = segments.next() else {
            return false;
        };
        let Some(url_repo) = segments.next() else {
            return false;
        };
        let Some(releases) = segments.next() else {
            return false;
        };
        if !url_owner.eq_ignore_ascii_case(owner)
            || !url_repo.eq_ignore_ascii_case(repo)
            || releases != "releases"
        {
            return false;
        }
        let rest: Vec<&str> = segments.collect();
        if rest.is_empty() || rest.iter().any(|s| s.is_empty() || *s == "." || *s == "..") {
            return false;
        }
    }
    true
}

fn try_resolve_via_github_api(
    spec: &GithubPluginSpec,
    expected_plugin_id: Option<&str>,
    api_url: &str,
    reject_prerelease: bool,
    allow_loopback_http: bool,
    cancel: &CancelToken,
) -> Result<Option<ResolvedPluginRelease>, String> {
    let (status, bytes) = fetch_small_bytes(api_url, true, allow_loopback_http, cancel)?;
    if status == 404 {
        return Ok(None);
    }
    if status != 200 {
        return Err(format!("GitHub Releases API returned HTTP {status}"));
    }
    let rel: GithubReleaseDoc = serde_json::from_slice(&bytes)
        .map_err(|_| "Failed to parse GitHub Release JSON".to_owned())?;
    if rel.draft || (reject_prerelease && rel.prerelease) {
        return Ok(None);
    }

    let mut fallback_sums = BTreeMap::new();
    let need_sums = rel.assets.iter().any(|a| {
        is_safe_irisplugin_filename(&a.name)
            && a.digest.as_deref().and_then(normalize_sha256).is_none()
    });
    if need_sums
        && let Some(sums_asset) = rel
            .assets
            .iter()
            .find(|a| a.name == "SHA256SUMS" || a.name == "SHA256SUMS.txt")
        && let Ok((200, sums_bytes)) = fetch_small_bytes(
            &sums_asset.browser_download_url,
            false,
            allow_loopback_http,
            cancel,
        )
        && let Ok(text) = std::str::from_utf8(&sums_bytes)
    {
        for (name, sha) in parse_sha256sums_entries(text) {
            fallback_sums.insert(name, sha);
        }
    }

    let mut candidates = Vec::new();
    for asset in &rel.assets {
        if !is_safe_irisplugin_filename(&asset.name) {
            continue;
        }
        if parse_trusted_github_url(&asset.browser_download_url, allow_loopback_http).is_err() {
            continue;
        }
        let Some(sha256) = asset
            .digest
            .as_deref()
            .and_then(normalize_sha256)
            .or_else(|| fallback_sums.get(&asset.name).cloned())
        else {
            continue;
        };
        candidates.push(CandidateEntry {
            name: asset.name.clone(),
            url: asset.browser_download_url.clone(),
            sha256,
        });
    }
    if candidates.is_empty() {
        return Ok(None);
    }

    let chosen = select_plugin_candidate(
        &candidates,
        spec.asset_hint.as_deref(),
        expected_plugin_id,
        &spec.owner,
        &spec.repo,
    )?;
    Ok(Some(ResolvedPluginRelease {
        owner: spec.owner.clone(),
        repo: spec.repo.clone(),
        release_tag: Some(rel.tag_name),
        download_url: chosen.url,
        sha256: chosen.sha256,
        published_at: rel.published_at.and_then(|s| s.parse().ok()),
    }))
}

/// Only GitHub release metadata tied to both verified archives can establish
/// publication order. CDN timestamps and local installation dates cannot.
pub(super) fn later_release_tag(
    spec: &GithubPluginSpec,
    target: &super::GithubCheckTarget,
    candidate: &ResolvedPluginRelease,
    config: &super::PluginUpdaterConfig,
    cancel: &CancelToken,
) -> Result<Option<String>, String> {
    let (Some(tag), Some(sha)) = (
        target.source.release_tag.as_deref(),
        target.source.archive_sha256.as_deref(),
    ) else {
        return Ok(None);
    };
    if !super::spec::valid_release_tag(tag) {
        return Ok(None);
    }
    let base = format!(
        "{}/repos/{}/{}/releases",
        config.github_api_base.trim_end_matches('/'),
        spec.owner,
        spec.repo
    );
    let resolve = |path: &str| {
        try_resolve_via_github_api(
            spec,
            Some(&target.plugin_id),
            &format!("{base}/{path}"),
            true,
            config.allow_loopback_http,
            cancel,
        )
    };
    let latest;
    let new = if candidate.published_at.is_some() {
        candidate
    } else {
        latest = resolve("latest")?;
        let Some(ref release) = latest else {
            return Ok(None);
        };
        release
    };
    if new.sha256 != candidate.sha256 || new.release_tag.as_deref() == Some(tag) {
        return Ok(None);
    }
    let Some(published) = new.published_at else {
        return Ok(None);
    };
    let Some(old) = resolve(&format!("tags/{tag}"))? else {
        return Ok(None);
    };
    if old.release_tag.as_deref() == Some(tag)
        && old.sha256 == sha
        && old.published_at.is_some_and(|date| published > date)
    {
        return Ok(new.release_tag.clone());
    }
    Ok(None)
}

fn select_plugin_candidate(
    candidates: &[CandidateEntry],
    asset_hint: Option<&str>,
    expected_plugin_id: Option<&str>,
    owner: &str,
    repo: &str,
) -> Result<CandidateEntry, String> {
    let filtered: Vec<&CandidateEntry> = if let Some(hint) = asset_hint {
        candidates
            .iter()
            .filter(|c| c.name.eq_ignore_ascii_case(hint))
            .collect()
    } else if let Some(pid) = expected_plugin_id {
        let exact = format!("{pid}.irisplugin");
        candidates
            .iter()
            .filter(|c| {
                c.name.eq_ignore_ascii_case(&exact)
                    || infer_version_from_asset_name(&c.name)
                        .is_some_and(|(parsed_id, _)| parsed_id.eq_ignore_ascii_case(pid))
            })
            .collect()
    } else {
        candidates.iter().collect()
    };

    let no_match =
        || format!("No matching .irisplugin package found in release for {owner}/{repo}");
    if filtered.is_empty() {
        return Err(no_match());
    }

    // Group by SHA-256 so `<id>.irisplugin` and `<id>-v0.0.2.irisplugin` (identical archive)
    // are recognized as a single plugin rather than a multi-plugin ambiguity.
    let mut by_sha: BTreeMap<&str, Vec<&CandidateEntry>> = BTreeMap::new();
    for c in &filtered {
        by_sha.entry(c.sha256.as_str()).or_default().push(*c);
    }

    if by_sha.len() > 1 {
        let names: Vec<&str> = by_sha
            .values()
            .filter_map(|group| group.first().map(|c| c.name.as_str()))
            .collect();
        return Err(format!(
            "Release for {owner}/{repo} contains multiple distinct plugin packages ({}); paste the specific .irisplugin asset URL to choose one",
            names.join(", ")
        ));
    }

    let group = by_sha.into_values().next().ok_or_else(no_match)?;
    // Prefer the `-vX.Y.Z.irisplugin` filename when available so version inference works on CDN path.
    group
        .iter()
        .copied()
        .find(|c| infer_version_from_asset_name(&c.name).is_some())
        .or_else(|| group.first().copied())
        .cloned()
        .ok_or_else(no_match)
}

pub(crate) fn download_verified_plugin_bytes(
    raw_url: &str,
    expected_sha256: &str,
    allow_loopback_http: bool,
    cancel: &CancelToken,
) -> Result<Vec<u8>, String> {
    let expected = normalize_sha256(expected_sha256)
        .ok_or_else(|| "Plugin package is missing a valid SHA-256 digest".to_owned())?;
    let url = parse_trusted_github_url(raw_url, allow_loopback_http)?;
    let scope = github_network_scope(url.clone(), allow_loopback_http);
    let deadline = Instant::now() + DOWNLOAD_TIMEOUT;
    let stream = open_stream(
        Request {
            method: "GET",
            url,
            headers: &BTreeMap::new(),
            body: None,
            range: None,
        },
        &scope,
        cancel,
        Some(deadline),
    )
    .map_err(|e| format!("Failed to connect to GitHub to download plugin package: {e:#}"))?;

    read_verified_package(stream, &expected, cancel, deadline)
}

pub(super) fn read_verified_package(
    mut stream: HttpStream,
    expected: &str,
    cancel: &CancelToken,
    deadline: Instant,
) -> Result<Vec<u8>, String> {
    if stream.status != 200 {
        return Err(format!(
            "Plugin package download returned HTTP {}",
            stream.status
        ));
    }
    if let Some(len) = stream
        .headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        && len > PACKAGE_LIMIT
    {
        return Err("Plugin package size exceeds the 32 MiB safety limit".into());
    }

    let mut out = Vec::new();
    let mut hasher = ShaContext::new(&SHA256);
    let mut buf = [0u8; 32 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err("Download cancelled".into());
        }
        if Instant::now() >= deadline {
            return Err("Plugin package download timed out".into());
        }
        let n = stream
            .body()
            .read(&mut buf)
            .map_err(|e| format!("Failed to read plugin package stream: {e}"))?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > PACKAGE_LIMIT {
            return Err("Plugin package size exceeds the 32 MiB safety limit".into());
        }
        hasher.update(&buf[..n]);
        out.extend_from_slice(&buf[..n]);
    }

    let actual_hex = crate::hex_encode(hasher.finish().as_ref());
    if actual_hex != expected {
        return Err(format!(
            "Plugin package SHA-256 verification failed (expected {expected:.12}..., got {actual_hex:.12}...)"
        ));
    }
    Ok(out)
}

pub(crate) fn parse_sha256sums_entries(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(raw_hash) = parts.next() else {
            continue;
        };
        let Some(raw_name) = parts.next() else {
            continue;
        };
        let clean_name = raw_name.trim_start_matches('*');
        if let Some(sha) = normalize_sha256(raw_hash) {
            out.push((clean_name.to_owned(), sha));
        }
    }
    out
}

pub(super) fn normalize_sha256(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix("sha256:").unwrap_or(trimmed).trim();
    let lower = hex.to_ascii_lowercase();
    crate::is_valid_sha256_hex(&lower).then_some(lower)
}

fn fetch_small_bytes(
    raw_url: &str,
    github_api: bool,
    allow_loopback_http: bool,
    cancel: &CancelToken,
) -> Result<(u16, Vec<u8>), String> {
    let url = parse_trusted_github_url(raw_url, allow_loopback_http)?;
    let scope = github_network_scope(url.clone(), allow_loopback_http);
    let mut headers = BTreeMap::new();
    if github_api {
        headers.insert(
            "Accept".to_owned(),
            "application/vnd.github+json".to_owned(),
        );
        headers.insert("X-GitHub-Api-Version".to_owned(), "2022-11-28".to_owned());
    }
    let deadline = Instant::now() + META_TIMEOUT;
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
    .map_err(|e| format!("Failed to fetch GitHub metadata: {e:#}"))?;

    let status = stream.status;
    if status != 200 {
        return Ok((status, Vec::new()));
    }
    let out = read_bounded(&mut stream, META_MAX_BYTES, false, cancel, deadline)
        .map_err(|e| e.to_string())?;
    Ok((200, out))
}

fn github_network_scope(url: Url, allow_loopback_http: bool) -> NetworkScope {
    NetworkScope::new(url).with_url_check(move |url| {
        parse_trusted_github_url(url.as_str(), allow_loopback_http)
            .map(|_| ())
            .map_err(anyhow::Error::msg)
    })
}

#[cfg(test)]
#[path = "tests/redirects.rs"]
mod redirect_tests;
