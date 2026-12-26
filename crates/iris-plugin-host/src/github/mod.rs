//! npm-style GitHub plugin installation specifiers, dual-channel GitHub Release
//! resolution (`SHA256SUMS` CDN + REST API fallback), and background update checks.

mod private;
mod registry;
mod remote;
mod spec;
mod updater;

pub use private::{PrivatePlugin, PrivatePluginError, list_private_plugins};
pub use registry::{
    DEFAULT_PLUGIN_REGISTRY_URL, MAX_REGISTRY_BYTES, MAX_REGISTRY_ENTRIES, PluginRegistry,
    RegistryEntry, RegistryKind, parse_registry_json,
};
pub use spec::{
    GithubPluginSpec, GithubPluginTarget, GithubSourceRecord, parse_github_plugin_spec,
};
pub use updater::{
    DEFAULT_GITHUB_API_BASE, DEFAULT_GITHUB_WEB_BASE, GithubCheckTarget, GithubDownload,
    GithubInstall, PluginUpdaterConfig, PluginUpdaterEvent, PluginUpdaterHandle,
};

pub(crate) use registry::error_locale;
pub(crate) use spec::is_strictly_newer_version;

pub(super) enum TrustedUrlError {
    InvalidUrl,
    HasCredentials,
    MissingHost,
    InsecureScheme(String),
    UntrustedHost(String),
}

/// Shared strict HTTPS + host allowlist URL validation used by both GitHub
/// release downloads and community plugin registry fetches.
pub(super) fn parse_trusted_https_url(
    raw: &str,
    allowed_hosts: &[&str],
    allow_loopback_http: bool,
) -> Result<url::Url, TrustedUrlError> {
    let parsed = url::Url::parse(raw).map_err(|_| TrustedUrlError::InvalidUrl)?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(TrustedUrlError::HasCredentials);
    }
    let host = parsed.host_str().ok_or(TrustedUrlError::MissingHost)?;
    if allow_loopback_http
        && parsed.scheme() == "http"
        && (host == "127.0.0.1" || host == "localhost" || host == "[::1]")
    {
        return Ok(parsed);
    }
    if parsed.scheme() != "https" {
        return Err(TrustedUrlError::InsecureScheme(parsed.scheme().to_owned()));
    }
    if !allowed_hosts
        .iter()
        .any(|allowed| host.eq_ignore_ascii_case(allowed))
    {
        return Err(TrustedUrlError::UntrustedHost(host.to_owned()));
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests;
