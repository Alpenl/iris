//! Release manifest fetching & target asset selection (`latest.json` CDN primary
//! with GitHub Releases REST API + `SHA256SUMS.txt` fallback).

use std::collections::BTreeMap;
use std::io::Read;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use iris_base::net::http_client::{HttpCancel, NetworkScope, Request, open_stream};
use iris_base::rt::CancelToken;
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use super::{
    InstallTargetKind, ReleaseAssetSpec, ReleaseUpdateInfo, TargetAssetKind, UpdaterConfig,
    parse_semver,
};

pub const DEFAULT_LATEST_JSON_URL: &str =
    "https://github.com/Alpenl/iris/releases/latest/download/latest.json";
pub const DEFAULT_GITHUB_API_LATEST_URL: &str =
    "https://api.github.com/repos/Alpenl/iris/releases/latest";

const MANIFEST_MAX_BYTES: usize = 512 * 1024;
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(20);

/// Canonical build target identifier matching `scripts/release/package.py`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlatformTarget {
    MacosArm64,
    MacosX86_64,
    WindowsX86_64,
}

impl PlatformTarget {
    pub const fn slug(self) -> &'static str {
        match self {
            Self::MacosArm64 => "macos-arm64",
            Self::MacosX86_64 => "macos-x86_64",
            Self::WindowsX86_64 => "windows-x86_64",
        }
    }
}

pub const fn current_platform_target() -> Option<PlatformTarget> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        return Some(PlatformTarget::MacosArm64);
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        return Some(PlatformTarget::MacosX86_64);
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        return Some(PlatformTarget::WindowsX86_64);
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "x86_64"),
    )))]
    {
        None
    }
}

/// Static CDN release manifest uploaded alongside GitHub Release assets (`latest.json`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LatestManifestDoc {
    pub schema: u32,
    pub version: String,
    pub tag: String,
    pub html_url: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub assets: Vec<LatestManifestAsset>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LatestManifestAsset {
    pub name: String,
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub size: Option<u64>,
}

#[derive(Deserialize)]
struct GithubReleaseResponse {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GithubReleaseAsset>,
}

#[derive(Deserialize)]
struct GithubReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    digest: Option<String>,
}

/// Validates that `raw` points to an authorized HTTPS GitHub release host (or loopback in tests).
pub(super) fn parse_trusted_update_url(raw: &str, allow_loopback_http: bool) -> Result<Url> {
    let url = Url::parse(raw.trim()).context("无效的更新地址 URL")?;
    if allow_loopback_http
        && url.scheme() == "http"
        && matches!(url.host(), Some(Host::Ipv4(v4)) if v4.is_loopback())
        && url.port().is_some_and(|p| p >= 1024)
    {
        return Ok(url);
    }
    if url.scheme() != "https" {
        bail!("更新地址必须使用 HTTPS 协议");
    }
    let Some(Host::Domain(host)) = url.host() else {
        bail!("更新地址主机名无效");
    };
    let host_lc = host.trim_end_matches('.').to_ascii_lowercase();
    if !matches!(
        host_lc.as_str(),
        "github.com"
            | "api.github.com"
            | "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
    ) {
        bail!("拒绝不受信任的更新源域名：{host_lc}");
    }
    Ok(url)
}

pub(super) fn normalize_sha256_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix("sha256:").unwrap_or(trimmed).trim();
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

pub(super) fn fetch_latest_release(
    config: &UpdaterConfig,
    cancel: &CancelToken,
) -> Result<ReleaseUpdateInfo> {
    let mut primary_err = None;
    if !config.latest_json_url.trim().is_empty() {
        match fetch_from_latest_json(config, cancel) {
            Ok(info) => return Ok(info),
            Err(err) => {
                if cancel.is_cancelled() {
                    return Err(err);
                }
                log::debug!("latest.json probe fell back to GitHub API: {err:#}");
                primary_err = Some(err);
            }
        }
    }
    if !config.github_api_latest_url.trim().is_empty() {
        match fetch_from_github_api(config, cancel) {
            Ok(info) => return Ok(info),
            Err(api_err) => {
                return Err(api_err);
            }
        }
    }
    Err(primary_err.unwrap_or_else(|| anyhow::anyhow!("未配置可用的更新检查端点")))
}

fn fetch_from_latest_json(
    config: &UpdaterConfig,
    cancel: &CancelToken,
) -> Result<ReleaseUpdateInfo> {
    let url = parse_trusted_update_url(&config.latest_json_url, config.allow_loopback_http)?;
    let bytes = fetch_bounded_bytes(&url, &BTreeMap::new(), cancel)?;
    let doc: LatestManifestDoc = crate::bounded_json::decode(&bytes, MANIFEST_MAX_BYTES)
        .map_err(|_| anyhow::anyhow!("解析 latest.json 失败"))?;
    if doc.schema != 1 {
        bail!("不支持的 latest.json schema 版本：{}", doc.schema);
    }
    let semver = parse_semver(&doc.version)
        .or_else(|| parse_semver(&doc.tag))
        .context("latest.json 中的版本号无效")?;
    let version = semver.to_string();
    let html_url = parse_trusted_update_url(&doc.html_url, config.allow_loopback_http)?.to_string();

    let mut verified_assets = Vec::with_capacity(doc.assets.len());
    for item in doc.assets {
        if let (Ok(asset_url), Some(sha256)) = (
            parse_trusted_update_url(&item.url, config.allow_loopback_http),
            normalize_sha256_hex(&item.sha256),
        ) {
            verified_assets.push(LatestManifestAsset {
                name: item.name,
                url: asset_url.to_string(),
                sha256,
                size: item.size,
            });
        }
    }

    let selected = config.platform_target.and_then(|pt| {
        select_asset_for_target(&version, pt, &config.install_target, &verified_assets)
    });

    Ok(ReleaseUpdateInfo {
        version,
        tag: doc.tag,
        html_url,
        notes: doc.notes,
        published_at: doc.published_at,
        asset: selected,
    })
}

fn fetch_from_github_api(
    config: &UpdaterConfig,
    cancel: &CancelToken,
) -> Result<ReleaseUpdateInfo> {
    let url = parse_trusted_update_url(&config.github_api_latest_url, config.allow_loopback_http)?;
    let mut headers = BTreeMap::new();
    headers.insert("Accept".into(), "application/vnd.github+json".into());
    let bytes = fetch_bounded_bytes(&url, &headers, cancel)?;
    let rel: GithubReleaseResponse = crate::bounded_json::decode(&bytes, MANIFEST_MAX_BYTES)
        .map_err(|_| anyhow::anyhow!("解析 GitHub Releases 响应失败"))?;
    if rel.draft || rel.prerelease {
        bail!("最新响应为草稿或预览版，已忽略");
    }
    let semver = parse_semver(&rel.tag_name).context("GitHub Release tag 不是稳定版语义版本号")?;
    let version = semver.to_string();
    let html_url = parse_trusted_update_url(&rel.html_url, config.allow_loopback_http)?.to_string();

    let mut fallback_sums = BTreeMap::<String, String>::new();
    let needs_sums_file = rel.assets.iter().any(|a| {
        a.name.starts_with("Iris-") && a.digest.as_deref().and_then(normalize_sha256_hex).is_none()
    });
    if needs_sums_file
        && let Some(sums_asset) = rel
            .assets
            .iter()
            .find(|a| a.name == "SHA256SUMS.txt" || a.name == "SHA256SUMS")
        && let Ok(sums_url) =
            parse_trusted_update_url(&sums_asset.browser_download_url, config.allow_loopback_http)
        && let Ok(sums_bytes) = fetch_bounded_bytes(&sums_url, &BTreeMap::new(), cancel)
        && let Ok(sums_text) = std::str::from_utf8(&sums_bytes)
    {
        fallback_sums = parse_sha256sums(sums_text);
    }

    let mut verified_assets = Vec::new();
    for asset in rel.assets {
        let sha = asset
            .digest
            .as_deref()
            .and_then(normalize_sha256_hex)
            .or_else(|| fallback_sums.get(&asset.name).cloned());
        if let (Ok(asset_url), Some(sha256)) = (
            parse_trusted_update_url(&asset.browser_download_url, config.allow_loopback_http),
            sha,
        ) {
            verified_assets.push(LatestManifestAsset {
                name: asset.name,
                url: asset_url.to_string(),
                sha256,
                size: asset.size,
            });
        }
    }

    let selected = config.platform_target.and_then(|pt| {
        select_asset_for_target(&version, pt, &config.install_target, &verified_assets)
    });

    Ok(ReleaseUpdateInfo {
        version,
        tag: rel.tag_name,
        html_url,
        notes: rel.body.unwrap_or_default(),
        published_at: rel.published_at,
        asset: selected,
    })
}

pub(super) fn parse_sha256sums(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let (Some(raw_hash), Some(raw_name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let clean_name = raw_name.trim_start_matches('*');
        if let Some(sha) = normalize_sha256_hex(raw_hash)
            && !clean_name.is_empty()
        {
            map.insert(clean_name.to_owned(), sha);
        }
    }
    map
}

/// Selects the optimal release asset for `(version, platform, install_target)`, preferring
/// signed `-release` packages over unsigned `-local` builds when both exist.
pub fn select_asset_for_target(
    version: &str,
    platform: PlatformTarget,
    install_target: &InstallTargetKind,
    assets: &[LatestManifestAsset],
) -> Option<ReleaseAssetSpec> {
    let slug = platform.slug();
    let candidates: Vec<(String, TargetAssetKind, bool)> = match platform {
        PlatformTarget::MacosArm64 | PlatformTarget::MacosX86_64 => vec![
            (
                format!("Iris-{version}-{slug}-release.zip"),
                TargetAssetKind::MacAppZip,
                true,
            ),
            (
                format!("Iris-{version}-{slug}-local.zip"),
                TargetAssetKind::MacAppZip,
                false,
            ),
        ],
        PlatformTarget::WindowsX86_64 => {
            let prefer_setup = matches!(
                install_target,
                InstallTargetKind::WindowsInnoInstaller { .. }
            );
            if prefer_setup {
                vec![
                    (
                        format!("Iris-{version}-{slug}-release-setup.exe"),
                        TargetAssetKind::WindowsSetupExe,
                        true,
                    ),
                    (
                        format!("Iris-{version}-{slug}-local-setup.exe"),
                        TargetAssetKind::WindowsSetupExe,
                        false,
                    ),
                ]
            } else {
                vec![
                    (
                        format!("Iris-{version}-{slug}-release.zip"),
                        TargetAssetKind::WindowsPortableZip,
                        true,
                    ),
                    (
                        format!("Iris-{version}-{slug}-local.zip"),
                        TargetAssetKind::WindowsPortableZip,
                        false,
                    ),
                    (
                        format!("Iris-{version}-{slug}-release-setup.exe"),
                        TargetAssetKind::WindowsSetupExe,
                        true,
                    ),
                    (
                        format!("Iris-{version}-{slug}-local-setup.exe"),
                        TargetAssetKind::WindowsSetupExe,
                        false,
                    ),
                ]
            }
        }
    };

    for (expected_name, kind, signed) in candidates {
        if let Some(found) = assets.iter().find(|a| a.name == expected_name)
            && let Some(sha256) = normalize_sha256_hex(&found.sha256)
        {
            return Some(ReleaseAssetSpec {
                name: found.name.clone(),
                url: found.url.clone(),
                sha256,
                size: found.size,
                kind,
                signed,
            });
        }
    }
    None
}

fn fetch_bounded_bytes(
    url: &Url,
    headers: &BTreeMap<String, String>,
    cancel: &HttpCancel,
) -> Result<Vec<u8>> {
    let scope = NetworkScope::new(url.clone());
    let deadline = Instant::now() + MANIFEST_TIMEOUT;
    let mut stream = open_stream(
        Request {
            method: "GET",
            url: url.clone(),
            headers,
            body: None,
            range: None,
        },
        &scope,
        cancel,
        Some(deadline),
    )?;
    if stream.status != 200 {
        bail!("HTTP {}", stream.status);
    }
    let mut out = Vec::with_capacity(4096);
    let mut buf = [0u8; 8192];
    loop {
        if cancel.is_cancelled() {
            bail!("已取消");
        }
        if Instant::now() >= deadline {
            bail!("读取更新清单超时");
        }
        let remain = (MANIFEST_MAX_BYTES + 1).saturating_sub(out.len());
        if remain == 0 {
            bail!("更新清单体积超过上限");
        }
        let cap = remain.min(buf.len());
        let n = stream.body().read(&mut buf[..cap])?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    if out.len() > MANIFEST_MAX_BYTES {
        bail!("更新清单体积超过 512 KiB 上限");
    }
    Ok(out)
}
