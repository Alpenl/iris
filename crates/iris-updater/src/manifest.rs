//! Release manifest fetching & target asset selection: an Ed25519-signed `latest.json`
//! (fetched directly from the CDN or discovered via the GitHub Releases REST API fallback)
//! is the only source that may select an installable asset; an unsigned release only
//! announces the new version.

use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use iris_base::net::http_client::proxy::HttpConnectRejected;
use iris_base::net::http_client::{
    HttpCancel, HttpClientError, HttpPhase, NetworkScope, Request, open_stream, read_bounded,
};
use iris_base::rt::{CancelToken, RetryError, RetryPolicy, WaitError, retry_with_deadline};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use super::signature::{MAX_SIGNATURE_FILE_BYTES, verify_manifest_signature};
use super::{
    DeltaTargetKind, InstallTargetKind, ReleaseAssetSpec, ReleaseDeltaSpec, ReleaseUpdateInfo,
    TargetAssetKind, UpdaterConfig, parse_semver, probe_dir_writable,
};

pub const DEFAULT_LATEST_JSON_URL: &str =
    "https://github.com/Alpenl/iris/releases/latest/download/latest.json";
pub const DEFAULT_GITHUB_API_LATEST_URL: &str =
    "https://api.github.com/repos/Alpenl/iris/releases/latest";
const OFFICIAL_RELEASE_TAG_PATH_PREFIX: &str = "/Alpenl/iris/releases/tag/";

pub(super) const MANIFEST_MAX_BYTES: usize = 512 * 1024;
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
        bail!("untrusted update host");
    }
    Ok(url)
}

/// Validates that a release page `html_url` points strictly to the official
/// `https://github.com/Alpenl/iris/releases/tag/v<version>` page (or loopback HTTP in tests),
/// preventing unsigned manifests or API responses from redirecting manual downloads elsewhere.
fn parse_trusted_release_page_url(
    raw: &str,
    version: &str,
    allow_loopback_http: bool,
) -> Result<Url> {
    let url = Url::parse(raw.trim()).context("invalid release page URL")?;
    if !url.username().is_empty() || url.password().is_some() {
        bail!("release page URL must not contain credentials");
    }
    if allow_loopback_http
        && url.scheme() == "http"
        && matches!(url.host(), Some(Host::Ipv4(v4)) if v4.is_loopback())
        && url.port().is_some_and(|p| p >= 1024)
    {
        return Ok(url);
    }
    if url.scheme() != "https" {
        bail!("release page URL must use HTTPS");
    }
    let Some(Host::Domain(host)) = url.host() else {
        bail!("invalid release page URL host");
    };
    if !host.eq_ignore_ascii_case("github.com") {
        bail!("untrusted release page host");
    }
    if url.port().is_some() {
        bail!("release page URL must not specify a custom port");
    }
    if url.query().is_some() || url.fragment().is_some() {
        bail!("release page URL must not contain query or fragment");
    }
    let expected_path = format!("{OFFICIAL_RELEASE_TAG_PATH_PREFIX}v{version}");
    if url.path() != expected_path {
        bail!("release page URL must point to the official release tag");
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
    cancel.check(None)?;
    let mut failures = Vec::new();
    if !config.latest_json_url.trim().is_empty() {
        match fetch_from_latest_json(config, cancel) {
            Ok(info) => return Ok(info),
            Err(err) => failures.push(format!("latest.json: {err}")),
        }
        cancel.check(None)?;
    }
    if !config.github_api_latest_url.trim().is_empty() {
        if let Some(primary) = failures.first() {
            log::debug!("{primary}, trying GitHub API");
        }
        match fetch_from_github_api(config, cancel) {
            Ok(info) => return Ok(info),
            Err(err) => failures.push(format!("GitHub API: {err}")),
        }
        cancel.check(None)?;
    }
    if failures.is_empty() {
        bail!("no update endpoint configured");
    }
    bail!("{}", failures.join(" | "))
}

fn fetch_from_latest_json(
    config: &UpdaterConfig,
    cancel: &CancelToken,
) -> Result<ReleaseUpdateInfo> {
    let url = parse_trusted_update_url(&config.latest_json_url, config.allow_loopback_http)?;
    let sig_url = signature_url(&url);
    let headers = update_request_headers(config);
    let bytes = fetch_bounded_bytes(&url, &headers, MANIFEST_MAX_BYTES, cancel)?;
    let signed = match verify_latest_json_at_url(config, &bytes, &sig_url, cancel) {
        Ok(()) => true,
        Err(err) => {
            cancel.check(None)?;
            log::warn!("latest.json is not trusted for auto-install: {err}");
            false
        }
    };
    parse_manifest_release_info(config, &bytes, signed)
}

fn signature_url(manifest_url: &Url) -> Url {
    let mut signature = manifest_url.clone();
    signature.set_path(&format!("{}.sig", signature.path()));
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
    let version = parse_semver(&doc.version)
        .or_else(|| parse_semver(&doc.tag))
        .context("invalid version in latest.json")?
        .to_string();
    let html_url =
        parse_trusted_release_page_url(&doc.html_url, &version, config.allow_loopback_http)?
            .to_string();

    let verified_assets: Vec<_> = doc
        .assets
        .into_iter()
        .filter_map(|item| {
            let url = parse_trusted_update_url(&item.url, config.allow_loopback_http)
                .ok()?
                .to_string();
            let sha256 = normalize_sha256_hex(&item.sha256)?;
            Some(LatestManifestAsset {
                url,
                sha256,
                ..item
            })
        })
        .collect();
    let verified_deltas: Vec<_> = doc
        .deltas
        .into_iter()
        .filter_map(|item| {
            let url = parse_trusted_update_url(&item.url, config.allow_loopback_http)
                .ok()?
                .to_string();
            let sha256 = normalize_sha256_hex(&item.sha256)?;
            let target_tree_sha256 = normalize_sha256_hex(&item.target_tree_sha256)?;
            (item.size > 0).then_some(LatestManifestDelta {
                url,
                sha256,
                target_tree_sha256,
                ..item
            })
        })
        .collect();

    let pt = config.platform_target.filter(|_| signed);
    let selected = pt.and_then(|pt| {
        select_asset_for_target(&version, pt, &config.install_target, &verified_assets)
    });
    let selected_delta = pt.zip(selected.as_ref()).and_then(|(pt, full)| {
        select_delta_for_target(
            &config.current_version,
            pt,
            &config.install_target,
            full,
            &verified_deltas,
        )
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

fn fetch_signed_api_manifest(
    config: &UpdaterConfig,
    manifest_url_raw: &str,
    sig_url_raw: &str,
    cancel: &CancelToken,
) -> Result<ReleaseUpdateInfo> {
    let manifest_url = parse_trusted_update_url(manifest_url_raw, config.allow_loopback_http)?;
    let sig_url = parse_trusted_update_url(sig_url_raw, config.allow_loopback_http)?;
    let bytes = fetch_bounded_bytes(
        &manifest_url,
        &update_request_headers(config),
        MANIFEST_MAX_BYTES,
        cancel,
    )?;
    verify_latest_json_at_url(config, &bytes, &sig_url, cancel)?;
    parse_manifest_release_info(config, &bytes, true)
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
    let sig = fetch_bounded_bytes(
        sig_url,
        &update_request_headers(config),
        MAX_SIGNATURE_FILE_BYTES,
        cancel,
    )
    .map_err(|err| anyhow::anyhow!("latest.json.sig: {err}"))?;
    verify_manifest_signature(&config.manifest_keys, manifest, &sig)
}

fn fetch_from_github_api(
    config: &UpdaterConfig,
    cancel: &CancelToken,
) -> Result<ReleaseUpdateInfo> {
    let url = parse_trusted_update_url(&config.github_api_latest_url, config.allow_loopback_http)?;
    let mut headers = update_request_headers(config);
    headers.insert("Accept".into(), "application/vnd.github+json".into());
    let bytes = fetch_bounded_bytes(&url, &headers, MANIFEST_MAX_BYTES, cancel)?;
    let rel: GithubReleaseResponse = iris_base::bounded_json::decode(&bytes, MANIFEST_MAX_BYTES)
        .map_err(|_| anyhow::anyhow!("failed to parse GitHub Releases response"))?;
    if rel.draft || rel.prerelease {
        bail!("latest release is a draft or prerelease");
    }
    let semver = parse_semver(&rel.tag_name)
        .context("GitHub Release tag is not a stable semantic version")?;
    let version = semver.to_string();
    let html_url =
        parse_trusted_release_page_url(&rel.html_url, &version, config.allow_loopback_http)?
            .to_string();

    // If the release includes both `latest.json` and `latest.json.sig` assets,
    // verify the Ed25519 signature over `latest.json` so CDN/redirect hiccups on
    // `releases/latest/download/latest.json` still allow verified in-place updates.
    if !config.manifest_keys.is_empty()
        && let Some(manifest_asset) = rel.assets.iter().find(|a| a.name == "latest.json")
        && let Some(sig_asset) = rel.assets.iter().find(|a| a.name == "latest.json.sig")
    {
        match fetch_signed_api_manifest(
            config,
            &manifest_asset.browser_download_url,
            &sig_asset.browser_download_url,
            cancel,
        ) {
            Ok(info) if info.version == version => return Ok(info),
            Ok(_) => log::warn!("signed latest.json version differs from GitHub release"),
            Err(err) => {
                cancel.check(None)?;
                log::warn!("GitHub API manifest is not trusted for auto-install: {err}");
            }
        }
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
        ) if probe_dir_writable(app_dir) => DeltaTargetKind::WindowsDir,
        _ => return None,
    };
    let require_inno = matches!(
        install_target,
        InstallTargetKind::WindowsInnoInstaller { .. }
    );

    deltas.iter().find_map(|d| {
        if parse_semver(&d.from_version)? != cur_sem
            || d.platform != slug
            || d.target_kind != expected_kind
            || (require_inno && !d.inno_compatible)
            || d.size == 0
            || full_asset.size.is_some_and(|full| d.size >= full)
        {
            return None;
        }
        Some(ReleaseDeltaSpec {
            from_version: cur_sem.to_string(),
            platform: d.platform.clone(),
            target_kind: d.target_kind,
            inno_compatible: d.inno_compatible,
            name: d.name.clone(),
            url: d.url.clone(),
            sha256: normalize_sha256_hex(&d.sha256)?,
            size: d.size,
            full_size: d.full_size.or(full_asset.size),
            target_tree_sha256: normalize_sha256_hex(&d.target_tree_sha256)?,
        })
    })
}

/// Only retain structured, non-secret diagnostics. Transport errors can contain
/// a proxy address or a signed redirect URL, including in their cause chain.
/// Shared by both manifest requests and streaming update archive downloads.
#[derive(Debug)]
pub(crate) enum HttpRequestError {
    Status(u16),
    Proxy(HttpConnectRejected),
    Client(HttpClientError),
    Io(HttpPhase, ErrorKind),
    Rejected(HttpPhase),
}

impl HttpRequestError {
    pub(crate) fn from_http(err: anyhow::Error, phase: HttpPhase) -> Self {
        if let Some(client) = err.downcast_ref::<HttpClientError>() {
            return Self::Client(*client);
        }
        if let Some(proxy) = err.downcast_ref::<HttpConnectRejected>() {
            return Self::Proxy(*proxy);
        }
        let phase = err.downcast_ref::<HttpPhase>().copied().unwrap_or(phase);
        match err.downcast_ref::<io::Error>() {
            Some(io) => Self::Io(phase, io.kind()),
            None => Self::Rejected(phase),
        }
    }

    pub(crate) fn retryable(&self) -> bool {
        if let Self::Status(code) | Self::Proxy(HttpConnectRejected { status: code }) = self {
            return matches!(code, 408 | 429 | 500..=599);
        }
        // ToSocketAddrs can report a temporary getaddrinfo failure without a
        // specific portable ErrorKind. Keep those retries local to DNS. Quotas,
        // address limits, cancellation and policy denials are never DNS I/O.
        if let Self::Io(HttpPhase::DnsLookup, kind) = self {
            return !matches!(
                kind,
                ErrorKind::InvalidInput
                    | ErrorKind::InvalidData
                    | ErrorKind::NotFound
                    | ErrorKind::PermissionDenied
                    | ErrorKind::Unsupported
                    | ErrorKind::OutOfMemory
            );
        }
        matches!(
            self,
            Self::Io(
                _,
                ErrorKind::UnexpectedEof
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::ConnectionRefused
                    | ErrorKind::BrokenPipe
                    | ErrorKind::TimedOut
                    | ErrorKind::WouldBlock
                    | ErrorKind::Interrupted
                    | ErrorKind::HostUnreachable
                    | ErrorKind::NetworkUnreachable
            )
        )
    }
}

impl std::fmt::Display for HttpRequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(code) => write!(f, "HTTP {code}"),
            Self::Proxy(err) => write!(f, "{err}"),
            Self::Client(err) => write!(f, "{err}"),
            Self::Io(phase, kind) => write!(f, "{phase}: {kind}"),
            Self::Rejected(phase) => write!(f, "{phase} rejected"),
        }
    }
}

fn fetch_bounded_bytes(
    url: &Url,
    headers: &BTreeMap<String, String>,
    max_bytes: usize,
    cancel: &HttpCancel,
) -> Result<Vec<u8>> {
    retry_manifest_request(cancel, |deadline| {
        fetch_bounded_bytes_once(url, headers, max_bytes, cancel, deadline)
    })
}

fn retry_manifest_request(
    cancel: &HttpCancel,
    mut request: impl FnMut(Instant) -> Result<Vec<u8>, HttpRequestError>,
) -> Result<Vec<u8>> {
    retry_with_deadline(
        cancel,
        RetryPolicy {
            max_attempts: MANIFEST_ATTEMPTS,
            timeout: MANIFEST_TIMEOUT,
            backoff: MANIFEST_RETRY_BACKOFF,
        },
        |_, deadline| request(deadline.instant()),
        HttpRequestError::retryable,
    )
    .map_err(|err| match err {
        RetryError::Cancelled => anyhow::Error::new(WaitError::Cancelled),
        RetryError::Failed { error, attempt } => anyhow::anyhow!("{error} (attempt {attempt})"),
    })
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
    max_bytes: usize,
    cancel: &HttpCancel,
    deadline: Instant,
) -> Result<Vec<u8>, HttpRequestError> {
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
    )
    .map_err(|err| HttpRequestError::from_http(err, HttpPhase::Request))?;
    if stream.status != 200 {
        return Err(HttpRequestError::Status(stream.status));
    }
    read_bounded(&mut stream, max_bytes, false, cancel, deadline)
        .map_err(|err| HttpRequestError::from_http(err, HttpPhase::ResponseBody))
}

#[cfg(test)]
mod tests {
    use super::{
        HttpCancel, HttpClientError, HttpPhase, HttpRequestError, UpdaterConfig,
        fetch_bounded_bytes, fetch_latest_release, retry_manifest_request, update_request_headers,
    };
    use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::thread;
    use url::Url;

    fn config(base: &str) -> UpdaterConfig {
        UpdaterConfig {
            current_version: "0.0.48".into(),
            latest_json_url: format!("{base}/latest.json?sig=private"),
            github_api_latest_url: format!("{base}/api/latest?token=secret"),
            updates_root: None,
            install_target: super::InstallTargetKind::Unsupported {
                reason: crate::FallbackReason::UnsupportedPlatform,
            },
            platform_target: None,
            allow_loopback_http: true,
            manifest_keys: vec![[1; 32]],
        }
    }

    fn accept_request(listener: &TcpListener, path: &str) -> TcpStream {
        let (stream, _) = listener.accept().unwrap();
        read_request(&stream, path);
        stream
    }

    fn read_request(stream: &TcpStream, path: &str) {
        stream
            .set_read_timeout(Some(super::MANIFEST_TIMEOUT))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut request).unwrap(), 0);
        }
        assert_eq!(request.split_whitespace().nth(1), Some(path));
    }

    #[test]
    fn signature_download_retries_proxy_outage_but_not_auth_failure() {
        use crate::tests::{public_key, sign_manifest};
        use ring::signature::Ed25519KeyPair;
        use std::time::{Duration, Instant};

        const CHILD: &str = "IRIS_TEST_UPDATE_PROXY";
        let key = Ed25519KeyPair::from_seed_unchecked(&[17; 32]).unwrap();
        let manifest = b"{\"schema\":1}";
        if std::env::var_os(CHILD).is_some() {
            let mut config = config("http://cdn.invalid");
            config.manifest_keys = vec![public_key(&key)];
            let url = Url::parse("http://cdn.invalid/latest.json.sig?sig=private").unwrap();
            let verify = || {
                super::verify_latest_json_at_url(&config, manifest, &url, &HttpCancel::default())
            };
            verify().expect("503 must retry through the proxy and verify the signature");
            let err = verify().unwrap_err();
            assert_eq!(
                format!("{err:#}"),
                "latest.json.sig: HTTP CONNECT proxy rejected tunnel with status 407 (attempt 1)"
            );
            return;
        }

        // Isolate proxy environment variables from concurrently running tests.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "manifest::tests::signature_download_retries_proxy_outage_but_not_auth_failure",
                "--nocapture",
            ])
            .stdout(std::process::Stdio::null())
            .env(CHILD, "1")
            .env(
                "HTTP_PROXY",
                format!("http://user:secret@{}", listener.local_addr().unwrap()),
            )
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .spawn()
            .unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        let mut attempts = 0;
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= end {
                let _ = child.kill();
                let _ = child.wait();
                panic!("timed out waiting for the signature client");
            }
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(e) => panic!("accept proxy connection: {e}"),
            };
            stream.set_nonblocking(false).unwrap();
            read_request(&stream, "cdn.invalid:80");
            attempts += 1;
            match attempts {
                1 => stream
                    .write_all(b"HTTP/1.1 503 Unavailable\r\n\r\n")
                    .unwrap(),
                2 => {
                    stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
                    read_request(&stream, "/latest.json.sig?sig=private");
                    let sig = sign_manifest(&key, manifest);
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                        sig.len()
                    )
                    .unwrap();
                    stream.write_all(&sig).unwrap();
                }
                _ => stream
                    .write_all(b"HTTP/1.1 407 private.proxy.example\r\n\r\n")
                    .unwrap(),
            }
        }
        assert!(child.wait().unwrap().success());
        assert_eq!(attempts, 3);
    }

    #[test]
    fn retries_truncated_manifest_response_within_the_same_budget() {
        let body = b"{\"schema\":1}".to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let (server_attempts, server_body) = (Arc::clone(&attempts), body.clone());
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = stream.read(&mut [0u8; 1024]);
                let attempt = server_attempts.fetch_add(1, Ordering::SeqCst);
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    server_body.len()
                )
                .unwrap();
                let end = if attempt == 0 {
                    server_body.len() / 2
                } else {
                    server_body.len()
                };
                stream.write_all(&server_body[..end]).unwrap();
            }
        });

        let url = Url::parse(&format!("http://{address}/latest.json")).unwrap();
        let bytes = fetch_bounded_bytes(
            &url,
            &Default::default(),
            super::MANIFEST_MAX_BYTES,
            &HttpCancel::default(),
        )
        .expect("a transient truncated manifest must be retried");
        server.join().unwrap();
        assert_eq!((bytes, attempts.load(Ordering::SeqCst)), (body, 2));
    }

    #[test]
    fn retries_uncategorized_resolver_failure_within_one_manifest_deadline() {
        let mut deadlines = Vec::new();
        let bytes = retry_manifest_request(&HttpCancel::default(), |deadline| {
            deadlines.push(deadline);
            if deadlines.len() == 1 {
                let error = HttpRequestError::from_http(
                    anyhow::Error::new(io::Error::other("private.proxy.example"))
                        .context(HttpPhase::DnsLookup),
                    HttpPhase::Request,
                );
                assert_eq!(
                    error.to_string(),
                    format!("system DNS lookup: {}", ErrorKind::Other)
                );
                return Err(error);
            }
            Ok(b"manifest".to_vec())
        })
        .unwrap();
        assert_eq!((&bytes[..], deadlines.len()), (&b"manifest"[..], 2));
        assert_eq!(deadlines[0], deadlines[1]);
    }

    #[test]
    fn manifest_retry_policy_keeps_limits_and_client_errors_fail_closed() {
        use HttpRequestError::{Client, Io, Rejected, Status};
        for status in [403, 407, 408, 429, 502, 503, 504, 600] {
            let proxy = super::HttpConnectRejected { status };
            let error = HttpRequestError::from_http(
                anyhow::Error::new(proxy).context(HttpPhase::ProxyConnect),
                HttpPhase::Request,
            );
            assert_eq!(error.retryable(), Status(status).retryable(), "{error}");
        }
        for error in [
            Status(403),
            Status(404),
            Status(600),
            Client(HttpClientError::Cancelled),
            Client(HttpClientError::Timeout),
            Client(HttpClientError::Denied),
            Rejected(HttpPhase::ResponseBody),
            Rejected(HttpPhase::DnsLookup),
            Io(HttpPhase::DnsLookup, ErrorKind::InvalidInput),
            Io(HttpPhase::DnsLookup, ErrorKind::PermissionDenied),
            Io(HttpPhase::DnsLookup, ErrorKind::NotFound),
            Io(HttpPhase::Request, ErrorKind::Other),
            Io(HttpPhase::TlsHandshake, ErrorKind::InvalidData),
        ] {
            assert!(!error.retryable(), "{error}");
        }
        for error in [
            Status(408),
            Status(429),
            Status(503),
            Io(HttpPhase::DnsLookup, ErrorKind::TimedOut),
            Io(HttpPhase::ProxyConnect, ErrorKind::ConnectionRefused),
            Io(HttpPhase::ResponseBody, ErrorKind::UnexpectedEof),
            Io(HttpPhase::Request, ErrorKind::ConnectionReset),
        ] {
            assert!(error.retryable(), "{error}");
        }
    }

    #[test]
    fn manifest_errors_keep_tls_phase_without_exposing_raw_transport_messages() {
        let source = io::Error::new(
            ErrorKind::UnexpectedEof,
            "https://example.test/asset?sig=secret",
        );
        let error = HttpRequestError::from_http(
            anyhow::Error::new(source).context(HttpPhase::TlsHandshake),
            HttpPhase::Request,
        );
        assert!(error.retryable());
        assert_eq!(
            error.to_string(),
            format!("TLS handshake: {}", ErrorKind::UnexpectedEof)
        );
        assert!(!format!("{error:?}").contains("secret"));
    }

    #[test]
    fn check_reports_both_failures_without_signed_urls_or_response_data() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = config(&format!("http://{}", listener.local_addr().unwrap()));
        let server = thread::spawn(move || {
            accept_request(&listener, "/latest.json?sig=private")
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 0\r\n\r\n",
                )
                .unwrap();
            accept_request(&listener, "/api/latest?token=secret")
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 7\r\n\r\nprivate")
                .unwrap();
        });
        let error = fetch_latest_release(&config, &HttpCancel::default()).unwrap_err();
        server.join().unwrap();
        assert_eq!(
            error.to_string(),
            "latest.json: HTTP response body rejected (attempt 1) | GitHub API: HTTP 403 (attempt 1)"
        );
        assert_eq!(format!("{error:#}"), error.to_string());
    }

    #[test]
    fn cancellation_during_api_signature_lookup_stops_release_discovery() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mut config = config(&base);
        config.latest_json_url.clear();
        let cancel = HttpCancel::default();
        let server_cancel = cancel.clone();
        let server = thread::spawn(move || {
            let api = serde_json::json!({
                "tag_name": "v0.0.50",
                "html_url": format!("{base}/release"),
                "assets": [
                    {"name": "latest.json", "browser_download_url": format!("{base}/latest.json")},
                    {"name": "latest.json.sig", "browser_download_url": format!("{base}/latest.json.sig")}
                ]
            }).to_string();
            write!(
                accept_request(&listener, "/api/latest?token=secret"),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{api}",
                api.len()
            )
            .unwrap();
            accept_request(&listener, "/latest.json")
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .unwrap();
            let _signature = accept_request(&listener, "/latest.json.sig");
            server_cancel.cancel();
        });
        let error = fetch_latest_release(&config, &cancel).unwrap_err();
        server.join().unwrap();
        assert_eq!(
            error.downcast_ref(),
            Some(&iris_base::rt::WaitError::Cancelled)
        );
    }

    #[test]
    fn update_requests_identify_the_running_client() {
        let headers = update_request_headers(&config("http://127.0.0.1:9090"));
        assert_eq!(
            headers.get("User-Agent"),
            Some(&"Iris-Updater/0.0.48".to_owned())
        );
    }

    #[test]
    fn release_page_html_url_must_bind_to_official_repo_and_version() {
        let prod_cfg = UpdaterConfig {
            allow_loopback_http: false,
            ..config("https://github.com/Alpenl/iris/releases/latest/download")
        };
        let loop_cfg = config("http://127.0.0.1:18080");

        let manifest_with_html = |html_url: &str| {
            serde_json::to_vec(&super::LatestManifestDoc {
                schema: 1,
                version: "0.0.50".into(),
                tag: "v0.0.50".into(),
                html_url: html_url.into(),
                published_at: None,
                notes: "Release".into(),
                assets: Vec::new(),
                deltas: Vec::new(),
            })
            .unwrap()
        };

        for bad_url in [
            "https://github.com/other/evil/releases/tag/v0.0.50",
            "https://github.com/other/evil/releases/tag/v9.9.9",
            "https://release-assets.githubusercontent.com/Alpenl/iris/releases/tag/v0.0.50",
            "https://objects.githubusercontent.com/Alpenl/iris/releases/tag/v0.0.50",
            "https://api.github.com/Alpenl/iris/releases/tag/v0.0.50",
            "https://github.com/Alpenl/iris/releases/download/v0.0.50/Iris.dmg",
            "https://github.com/Alpenl/iris/releases/tag/v9.9.9",
            "https://github.com/Alpenl/iris/releases/tag/v0.0.50?next=evil",
            "https://github.com/Alpenl/iris/releases/tag/v0.0.50#frag",
            "https://github.com/Alpenl/iris/releases/tag/v0.0.50/../../evil",
            "https://github.com./Alpenl/iris/releases/tag/v0.0.50",
            "https://user:pass@github.com/Alpenl/iris/releases/tag/v0.0.50",
            "http://github.com/Alpenl/iris/releases/tag/v0.0.50",
        ] {
            let raw = manifest_with_html(bad_url);
            for (label, cfg) in [("prod", &prod_cfg), ("loopback", &loop_cfg)] {
                for signed in [false, true] {
                    assert!(
                        super::parse_manifest_release_info(cfg, &raw, signed).is_err(),
                        "must reject untrusted html_url={bad_url} ({label}, signed={signed})"
                    );
                }
            }
        }

        // Loopback HTTP html_url is rejected in production mode, allowed only in test loopback mode.
        let loop_html = manifest_with_html("http://127.0.0.1:18080/releases/v0.0.50");
        assert!(super::parse_manifest_release_info(&prod_cfg, &loop_html, false).is_err());
        let parsed_loop = super::parse_manifest_release_info(&loop_cfg, &loop_html, false).unwrap();
        assert_eq!(
            parsed_loop.html_url,
            "http://127.0.0.1:18080/releases/v0.0.50"
        );

        // Official repository tag URL passes in both unsigned and signed flows.
        let official = "https://github.com/Alpenl/iris/releases/tag/v0.0.50";
        let good_raw = manifest_with_html(official);
        let unsigned = super::parse_manifest_release_info(&prod_cfg, &good_raw, false).unwrap();
        assert_eq!(unsigned.html_url, official);
        assert!(unsigned.asset.is_none() && unsigned.delta.is_none());
        let signed = super::parse_manifest_release_info(&prod_cfg, &good_raw, true).unwrap();
        assert_eq!(signed.html_url, official);

        // GitHub API fallback must apply the same strict release page URL binding.
        for (api_html, expect_ok) in [
            ("https://github.com/other/evil/releases/tag/v0.0.50", false),
            (
                "https://release-assets.githubusercontent.com/evil/payload.dmg",
                false,
            ),
            (official, true),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let mut api_cfg = config(&base);
            api_cfg.latest_json_url.clear();
            let body = serde_json::json!({
                "tag_name": "v0.0.50",
                "html_url": api_html,
                "draft": false,
                "prerelease": false,
                "assets": []
            })
            .to_string();
            let server = thread::spawn(move || {
                write!(
                    accept_request(&listener, "/api/latest?token=secret"),
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            });
            let res = fetch_latest_release(&api_cfg, &HttpCancel::default());
            server.join().unwrap();
            assert_eq!(res.is_ok(), expect_ok, "GitHub API html_url={api_html}");
            if expect_ok {
                assert_eq!(res.unwrap().html_url, official);
            }
        }
    }
}
