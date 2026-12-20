//! Release manifest fetching & target asset selection: an Ed25519-signed `latest.json`
//! (fetched directly from the CDN or discovered via the GitHub Releases REST API fallback)
//! is the only source that may select an installable asset; an unsigned release only
//! announces the new version.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use iris_base::net::http_client::{HttpCancel, NetworkScope, Request, open_stream, read_bounded};
use iris_base::rt::CancelToken;
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use super::signature::verify_manifest_signature;
use super::{
    DeltaTargetKind, InstallTargetKind, ReleaseAssetSpec, ReleaseDeltaSpec, ReleaseUpdateInfo,
    TargetAssetKind, UpdaterConfig, parse_semver, probe_dir_writable,
};

pub const DEFAULT_LATEST_JSON_URL: &str =
    "https://github.com/Alpenl/iris/releases/latest/download/latest.json";
pub const DEFAULT_GITHUB_API_LATEST_URL: &str =
    "https://api.github.com/repos/Alpenl/iris/releases/latest";

const MANIFEST_MAX_BYTES: usize = 512 * 1024;
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(45);
const MANIFEST_ATTEMPTS: u32 = 5;
const MANIFEST_RETRY_BACKOFF: Duration = Duration::from_millis(500);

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
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some(PlatformTarget::MacosArm64)
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some(PlatformTarget::MacosX86_64)
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some(PlatformTarget::WindowsX86_64)
    } else {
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deltas: Vec<LatestManifestDelta>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LatestManifestAsset {
    pub name: String,
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub size: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LatestManifestDelta {
    pub from_version: String,
    pub platform: String,
    pub target_kind: DeltaTargetKind,
    #[serde(default)]
    pub inno_compatible: bool,
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub full_size: Option<u64>,
    pub target_tree_sha256: String,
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
    assets: Vec<GithubReleaseApiAsset>,
}

#[derive(Deserialize)]
struct GithubReleaseApiAsset {
    name: String,
    browser_download_url: String,
}

/// Validates that `raw` points to an authorized HTTPS GitHub release host (or loopback in tests).
pub(super) fn parse_trusted_update_url(raw: &str, allow_loopback_http: bool) -> Result<Url> {
    let url = Url::parse(raw.trim()).context("invalid update URL")?;
    if !url.username().is_empty() || url.password().is_some() {
        bail!("update URL must not contain credentials");
    }
    if allow_loopback_http
        && url.scheme() == "http"
        && matches!(url.host(), Some(Host::Ipv4(v4)) if v4.is_loopback())
        && url.port().is_some_and(|p| p >= 1024)
    {
        return Ok(url);
    }
    if url.scheme() != "https" {
        bail!("update URL must use HTTPS");
    }
    let Some(Host::Domain(host)) = url.host() else {
        bail!("invalid update URL host");
    };
    let host_lc = host.trim_end_matches('.').to_ascii_lowercase();
    if !matches!(
        host_lc.as_str(),
        "github.com"
            | "api.github.com"
            | "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
    ) {
        bail!("untrusted update host: {host_lc}");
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
    Err(primary_err.unwrap_or_else(|| anyhow::anyhow!("no update endpoint configured")))
}

fn fetch_from_latest_json(
    config: &UpdaterConfig,
    cancel: &CancelToken,
) -> Result<ReleaseUpdateInfo> {
    let url = parse_trusted_update_url(&config.latest_json_url, config.allow_loopback_http)?;
    let sig_url = signature_url(&url);
    let headers = update_request_headers(config);
    let bytes = fetch_bounded_bytes(&url, &headers, cancel)?;
    let signed = match verify_latest_json_at_url(config, &bytes, &sig_url, cancel) {
        Ok(()) => true,
        Err(err) => {
            if cancel.is_cancelled() {
                return Err(err);
            }
            log::warn!("latest.json is not trusted for auto-install: {err:#}");
            false
        }
    };
    parse_manifest_release_info(config, &bytes, signed)
}

fn signature_url(manifest_url: &Url) -> Url {
    let mut signature = manifest_url.clone();
    let path = signature.path();
    signature.set_path(&format!("{path}.sig"));
    signature.set_fragment(None);
    signature
}

fn parse_manifest_release_info(
    config: &UpdaterConfig,
    bytes: &[u8],
    signed: bool,
) -> Result<ReleaseUpdateInfo> {
    let doc: LatestManifestDoc = iris_base::bounded_json::decode(bytes, MANIFEST_MAX_BYTES)
        .map_err(|_| anyhow::anyhow!("failed to parse latest.json"))?;
    if doc.schema != 1 {
        bail!("unsupported latest.json schema version: {}", doc.schema);
    }
    let semver = parse_semver(&doc.version)
        .or_else(|| parse_semver(&doc.tag))
        .context("invalid version in latest.json")?;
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

    let mut verified_deltas = Vec::with_capacity(doc.deltas.len());
    for item in doc.deltas {
        if let (Ok(delta_url), Some(sha256), Some(tree_sha256)) = (
            parse_trusted_update_url(&item.url, config.allow_loopback_http),
            normalize_sha256_hex(&item.sha256),
            normalize_sha256_hex(&item.target_tree_sha256),
        ) && item.size > 0
        {
            verified_deltas.push(LatestManifestDelta {
                from_version: item.from_version,
                platform: item.platform,
                target_kind: item.target_kind,
                inno_compatible: item.inno_compatible,
                name: item.name,
                url: delta_url.to_string(),
                sha256,
                size: item.size,
                full_size: item.full_size,
                target_tree_sha256: tree_sha256,
            });
        }
    }

    let selected = config.platform_target.filter(|_| signed).and_then(|pt| {
        select_asset_for_target(&version, pt, &config.install_target, &verified_assets)
    });
    let selected_delta = config.platform_target.filter(|_| signed).and_then(|pt| {
        selected.as_ref().and_then(|full| {
            select_delta_for_target(
                &config.current_version,
                pt,
                &config.install_target,
                full,
                &verified_deltas,
            )
        })
    });

    Ok(ReleaseUpdateInfo {
        version,
        tag: doc.tag,
        html_url,
        notes: doc.notes,
        published_at: doc.published_at,
        asset: selected,
        delta: selected_delta,
    })
}

fn verify_latest_json_at(
    config: &UpdaterConfig,
    manifest: &[u8],
    sig_url_raw: &str,
    cancel: &CancelToken,
) -> Result<()> {
    let sig_url = parse_trusted_update_url(sig_url_raw, config.allow_loopback_http)?;
    verify_latest_json_at_url(config, manifest, &sig_url, cancel)
}

fn verify_latest_json_at_url(
    config: &UpdaterConfig,
    manifest: &[u8],
    sig_url: &Url,
    cancel: &CancelToken,
) -> Result<()> {
    if config.manifest_keys.is_empty() {
        bail!("no update signing public key configured");
    }
    let sig = fetch_bounded_bytes(sig_url, &update_request_headers(config), cancel)?;
    verify_manifest_signature(&config.manifest_keys, manifest, &sig)
}

fn fetch_from_github_api(
    config: &UpdaterConfig,
    cancel: &CancelToken,
) -> Result<ReleaseUpdateInfo> {
    let url = parse_trusted_update_url(&config.github_api_latest_url, config.allow_loopback_http)?;
    let mut headers = update_request_headers(config);
    headers.insert("Accept".into(), "application/vnd.github+json".into());
    let bytes = fetch_bounded_bytes(&url, &headers, cancel)?;
    let rel: GithubReleaseResponse = iris_base::bounded_json::decode(&bytes, MANIFEST_MAX_BYTES)
        .map_err(|_| anyhow::anyhow!("failed to parse GitHub Releases response"))?;
    if rel.draft || rel.prerelease {
        bail!("latest release is a draft or prerelease");
    }
    let semver = parse_semver(&rel.tag_name)
        .context("GitHub Release tag is not a stable semantic version")?;
    let version = semver.to_string();
    let html_url = parse_trusted_update_url(&rel.html_url, config.allow_loopback_http)?.to_string();

    // If the release includes both `latest.json` and `latest.json.sig` assets,
    // verify the Ed25519 signature over `latest.json` so CDN/redirect hiccups on
    // `releases/latest/download/latest.json` still allow verified in-place updates.
    if !config.manifest_keys.is_empty()
        && let Some(manifest_asset) = rel.assets.iter().find(|a| a.name == "latest.json")
        && let Some(sig_asset) = rel.assets.iter().find(|a| a.name == "latest.json.sig")
        && let Ok(manifest_url) = parse_trusted_update_url(
            &manifest_asset.browser_download_url,
            config.allow_loopback_http,
        )
        && let Ok(manifest_bytes) =
            fetch_bounded_bytes(&manifest_url, &update_request_headers(config), cancel)
        && verify_latest_json_at(
            config,
            &manifest_bytes,
            &sig_asset.browser_download_url,
            cancel,
        )
        .is_ok()
        && let Ok(signed_info) = parse_manifest_release_info(config, &manifest_bytes, true)
        && signed_info.version == version
    {
        return Ok(signed_info);
    }

    // Without an Ed25519-signed `latest.json`, the REST API response never selects an
    // installable asset: the user is notified and pointed at the release page.
    Ok(ReleaseUpdateInfo {
        version,
        tag: rel.tag_name,
        html_url,
        notes: rel.body.unwrap_or_default(),
        published_at: rel.published_at,
        asset: None,
        delta: None,
    })
}

/// Selects the canonical release asset for `(version, platform, install_target)`:
/// `Iris-{version}-{slug}.zip` or `Iris-{version}-{slug}-setup.exe`.
///
/// For [`InstallTargetKind::WindowsPortableDir`], only portable `.zip` assets match; if a
/// release ships only the Windows installer (`-setup.exe`), this returns `None` so portable
/// installations cleanly notify and link to the release page instead of staging an incompatible
/// installer.
pub fn select_asset_for_target(
    version: &str,
    platform: PlatformTarget,
    install_target: &InstallTargetKind,
    assets: &[LatestManifestAsset],
) -> Option<ReleaseAssetSpec> {
    let slug = platform.slug();
    let (expected_name, kind) = match platform {
        PlatformTarget::MacosArm64 | PlatformTarget::MacosX86_64 => (
            format!("Iris-{version}-{slug}.zip"),
            TargetAssetKind::MacAppZip,
        ),
        PlatformTarget::WindowsX86_64 => match install_target {
            InstallTargetKind::WindowsPortableDir { .. } => (
                format!("Iris-{version}-{slug}.zip"),
                TargetAssetKind::WindowsPortableZip,
            ),
            InstallTargetKind::WindowsInnoInstaller { .. }
            | InstallTargetKind::MacAppBundle { .. }
            | InstallTargetKind::Unsupported { .. } => (
                format!("Iris-{version}-{slug}-setup.exe"),
                TargetAssetKind::WindowsSetupExe,
            ),
        },
    };

    let found = assets.iter().find(|a| a.name == expected_name)?;
    let sha256 = normalize_sha256_hex(&found.sha256)?;
    Some(ReleaseAssetSpec {
        name: found.name.clone(),
        url: found.url.clone(),
        sha256,
        size: found.size,
        kind,
    })
}

/// Selects a signed incremental `.delta.zip` matching `(current_version, platform, install_target)`
/// when it is strictly smaller than `full_asset` and safe to apply in place.
pub fn select_delta_for_target(
    current_version: &str,
    platform: PlatformTarget,
    install_target: &InstallTargetKind,
    full_asset: &ReleaseAssetSpec,
    deltas: &[LatestManifestDelta],
) -> Option<ReleaseDeltaSpec> {
    let cur_sem = parse_semver(current_version)?;
    let slug = platform.slug();
    let expected_kind = match (platform, install_target) {
        (
            PlatformTarget::MacosArm64 | PlatformTarget::MacosX86_64,
            InstallTargetKind::MacAppBundle { .. },
        ) => DeltaTargetKind::MacAppZip,
        (PlatformTarget::WindowsX86_64, InstallTargetKind::WindowsPortableDir { .. }) => {
            DeltaTargetKind::WindowsDir
        }
        (
            PlatformTarget::WindowsX86_64,
            InstallTargetKind::WindowsInnoInstaller { app_dir, .. },
        ) => {
            if !probe_dir_writable(app_dir) {
                return None;
            }
            DeltaTargetKind::WindowsDir
        }
        _ => return None,
    };
    let require_inno_compat = matches!(
        install_target,
        InstallTargetKind::WindowsInnoInstaller { .. }
    );

    deltas.iter().find_map(|d| {
        if parse_semver(&d.from_version)? != cur_sem {
            return None;
        }
        if d.platform != slug || d.target_kind != expected_kind {
            return None;
        }
        if require_inno_compat && !d.inno_compatible {
            return None;
        }
        if d.size == 0 || full_asset.size.is_some_and(|full| d.size >= full) {
            return None;
        }
        let sha256 = normalize_sha256_hex(&d.sha256)?;
        let target_tree_sha256 = normalize_sha256_hex(&d.target_tree_sha256)?;
        Some(ReleaseDeltaSpec {
            from_version: cur_sem.to_string(),
            platform: d.platform.clone(),
            target_kind: d.target_kind,
            inno_compatible: d.inno_compatible,
            name: d.name.clone(),
            url: d.url.clone(),
            sha256,
            size: d.size,
            full_size: d.full_size.or(full_asset.size),
            target_tree_sha256,
        })
    })
}

fn fetch_bounded_bytes(
    url: &Url,
    headers: &BTreeMap<String, String>,
    cancel: &HttpCancel,
) -> Result<Vec<u8>> {
    let deadline = Instant::now() + MANIFEST_TIMEOUT;
    let mut last_error = None;
    for attempt in 1..=MANIFEST_ATTEMPTS {
        if cancel.is_cancelled() {
            bail!("HTTP request cancelled");
        }
        match fetch_bounded_bytes_once(url, headers, cancel, deadline) {
            Ok(bytes) => return Ok(bytes),
            Err(err) => {
                if !retryable_manifest_error(&err) || attempt == MANIFEST_ATTEMPTS {
                    return Err(err);
                }
                last_error = Some(err);
                let backoff_until = Instant::now() + MANIFEST_RETRY_BACKOFF;
                while Instant::now() < backoff_until {
                    if cancel.is_cancelled() {
                        bail!("HTTP request cancelled");
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }
    Err(last_error.expect("manifest retry loop must record a failure"))
}

fn update_request_headers(config: &UpdaterConfig) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    headers.insert(
        "User-Agent".into(),
        format!("Iris-Updater/{}", config.current_version),
    );
    headers
}

fn fetch_bounded_bytes_once(
    url: &Url,
    headers: &BTreeMap<String, String>,
    cancel: &HttpCancel,
    deadline: Instant,
) -> Result<Vec<u8>> {
    let scope = NetworkScope::new(url.clone());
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
    read_bounded(&mut stream, MANIFEST_MAX_BYTES, false, cancel, deadline)
}

fn retryable_manifest_error(err: &anyhow::Error) -> bool {
    let text = err.to_string();
    if text.contains("byte limit") || text.contains("unsupported content encoding") {
        return false;
    }
    if let Some(code) = text
        .strip_prefix("HTTP ")
        .and_then(|s| s.parse::<u16>().ok())
    {
        return code == 408 || code == 429 || code >= 500;
    }
    !text.contains("cancelled") && !text.contains("deadline exceeded")
}

#[cfg(test)]
mod tests {
    use super::{fetch_bounded_bytes, retryable_manifest_error, update_request_headers};
    use anyhow::anyhow;
    use iris_base::net::http_client::HttpCancel;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::thread;
    use url::Url;

    #[test]
    fn retries_truncated_manifest_response_within_the_same_budget() {
        let body = b"{\"schema\":1}".to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let server_attempts = Arc::clone(&attempts);
        let server_body = body.clone();
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 1024];
                let _ = stream.read(&mut request);
                let attempt = server_attempts.fetch_add(1, Ordering::SeqCst);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    server_body.len()
                );
                stream.write_all(header.as_bytes()).unwrap();
                if attempt == 0 {
                    stream
                        .write_all(&server_body[..server_body.len() / 2])
                        .unwrap();
                } else {
                    stream.write_all(&server_body).unwrap();
                }
            }
        });

        let url = Url::parse(&format!("http://{address}/latest.json")).unwrap();
        let bytes = fetch_bounded_bytes(&url, &Default::default(), &HttpCancel::default())
            .expect("a transient truncated manifest must be retried");
        server.join().unwrap();
        assert_eq!(bytes, body);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn manifest_retry_policy_keeps_limits_and_client_errors_fail_closed() {
        assert!(!retryable_manifest_error(&anyhow!(
            "HTTP body exceeds byte limit"
        )));
        assert!(!retryable_manifest_error(&anyhow!("HTTP 404")));
        assert!(retryable_manifest_error(&anyhow!("truncated HTTP body")));
        assert!(retryable_manifest_error(&anyhow!("HTTP 503")));
    }

    #[test]
    fn update_requests_identify_the_running_client() {
        let mut config = super::UpdaterConfig::production();
        config.current_version = "0.0.48".into();
        let headers = update_request_headers(&config);
        assert_eq!(
            headers.get("User-Agent"),
            Some(&"Iris-Updater/0.0.48".to_owned())
        );
    }
}
