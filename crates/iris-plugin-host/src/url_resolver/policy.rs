//! Pure URL, Origin, network declaration, and HTTP header policy validation
//! shared by manifest/command validation and runtime network enforcement.
use iris_api::v2::{
    Capability, ErrorCode, HostRule, NetworkDeclaration, SubtitleTransferMode,
    SubtitleTransferSpec, enhance::SUBTITLE_TRANSFER_MAX_PAYLOAD_BYTES,
};
use iris_base::net::http_client::{
    AddressKind, HeaderValidationError, address_kind, validate_header_pairs,
};
use std::{collections::BTreeSet, net::IpAddr};
use url::{Host, Url};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransportKind {
    Http,
    WebSocket,
    Tcp { tls: bool },
}

impl TransportKind {
    pub(crate) fn capability(self) -> Capability {
        match self {
            Self::Http => Capability::NetHttp,
            Self::WebSocket => Capability::NetWs,
            Self::Tcp { .. } => Capability::NetTcp,
        }
    }

    pub(crate) fn scheme(self, value: &str) -> bool {
        match self {
            Self::Http => matches!(value, "http" | "https"),
            Self::WebSocket => matches!(value, "ws" | "wss"),
            Self::Tcp { tls } => value == if tls { "https" } else { "http" },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Origin {
    pub scheme: String,
    pub host: String,
    pub port: u16,
}

impl Origin {
    pub(crate) fn of(url: &Url) -> Result<Self, ErrorCode> {
        Ok(Self {
            scheme: url.scheme().into(),
            host: normalize_host(url.host_str().ok_or(ErrorCode::InvalidArgument)?)?,
            port: url
                .port_or_known_default()
                .ok_or(ErrorCode::InvalidArgument)?,
        })
    }

    pub(crate) fn display(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!("{}://{}:{}", self.scheme, host, self.port)
    }

    pub(crate) fn http_equivalent(&self) -> Self {
        let scheme = match self.scheme.as_str() {
            "ws" => "http",
            "wss" => "https",
            other => other,
        };
        Self {
            scheme: scheme.into(),
            host: self.host.clone(),
            port: self.port,
        }
    }
}

pub(crate) fn normalize_url(raw: &str, kind: TransportKind) -> Result<Url, ErrorCode> {
    if raw.len() > 8192
        || raw.trim() != raw
        || raw.bytes().any(|c| c <= 0x20 || c == 0x7f || c == b'\\')
    {
        return Err(ErrorCode::InvalidArgument);
    }
    let rewritten;
    let effective = match kind {
        TransportKind::Tcp { tls: false } if raw.starts_with("tcp://") => {
            if Url::parse(raw)
                .map_err(|_| ErrorCode::InvalidArgument)?
                .port()
                .is_none()
            {
                return Err(ErrorCode::InvalidArgument);
            }
            rewritten = format!("http://{}", &raw["tcp://".len()..]);
            rewritten.as_str()
        }
        TransportKind::Tcp { tls: true } if raw.starts_with("tls://") => {
            if Url::parse(raw)
                .map_err(|_| ErrorCode::InvalidArgument)?
                .port()
                .is_none()
            {
                return Err(ErrorCode::InvalidArgument);
            }
            rewritten = format!("https://{}", &raw["tls://".len()..]);
            rewritten.as_str()
        }
        _ => raw,
    };
    let mut url = Url::parse(effective).map_err(|_| ErrorCode::InvalidArgument)?;
    if !kind.scheme(url.scheme())
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host().is_none()
        || url.port_or_known_default() == Some(0)
    {
        return Err(ErrorCode::Denied);
    }
    let host = normalize_host(url.host_str().ok_or(ErrorCode::InvalidArgument)?)?;
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    url.set_host(Some(&host))
        .map_err(|_| ErrorCode::InvalidArgument)?;
    url.set_fragment(None);
    Ok(url)
}

pub(crate) fn parse_consent_origin_url(raw: &str) -> Result<(Origin, TransportKind), ErrorCode> {
    for kind in [
        TransportKind::Http,
        TransportKind::WebSocket,
        TransportKind::Tcp { tls: false },
        TransportKind::Tcp { tls: true },
    ] {
        if let Ok(url) = normalize_url(raw, kind) {
            return Ok((Origin::of(&url)?.http_equivalent(), kind));
        }
    }
    Err(ErrorCode::Denied)
}

pub(crate) fn normalize_host(raw: &str) -> Result<String, ErrorCode> {
    let raw = raw.trim_end_matches('.');
    if raw.is_empty() || raw.len() > 253 {
        return Err(ErrorCode::InvalidArgument);
    }
    if let Ok(ip) = raw.parse::<IpAddr>() {
        return Ok(ip.to_string());
    }
    let host = Host::parse(raw).map_err(|_| ErrorCode::InvalidArgument)?;
    Ok(match host {
        Host::Ipv4(ip) => ip.to_string(),
        Host::Ipv6(ip) => ip.to_string(),
        Host::Domain(host) => {
            if host.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            }) {
                return Err(ErrorCode::InvalidArgument);
            }
            host.to_ascii_lowercase()
        }
    })
}

pub(crate) fn matches_host(rule: &str, host: &str) -> bool {
    if let Some(base) = rule.strip_prefix("*.") {
        host.strip_suffix(base)
            .is_some_and(|prefix| prefix.ends_with('.') && prefix.len() > 1)
    } else {
        rule == host
    }
}

fn normalize_rule(rule: &mut HostRule, tcp: bool) -> Result<(), ErrorCode> {
    let wildcard = rule.host.starts_with("*.");
    let base = normalize_host(rule.host.strip_prefix("*.").unwrap_or(&rule.host))?;
    if wildcard && (tcp || base.parse::<IpAddr>().is_ok()) {
        return Err(ErrorCode::InvalidArgument);
    }
    rule.host = if wildcard { format!("*.{base}") } else { base };
    if rule.ports.is_empty()
        || rule.ports.len() > 32
        || rule.ports.contains(&0)
        || rule.schemes.is_empty()
        || rule.schemes.len() > 4
        || rule.schemes.iter().any(|s| {
            if tcp {
                !matches!(s.as_str(), "tcp" | "tls")
            } else {
                !matches!(s.as_str(), "http" | "https" | "ws" | "wss")
            }
        })
    {
        return Err(ErrorCode::InvalidArgument);
    }
    rule.ports.sort_unstable();
    rule.ports.dedup();
    rule.schemes.sort();
    rule.schemes.dedup();
    Ok(())
}

pub(crate) fn validate_declaration(value: &mut NetworkDeclaration) -> Result<(), ErrorCode> {
    if value.net_hosts.len() > 128
        || value.tcp_targets.len() > 32
        || value.public_ports.len() > 32
        || value.public_ports.contains(&0)
    {
        return Err(ErrorCode::QuotaExceeded);
    }
    // Runtime grants may come from user-entered internationalized domains.
    // Convert just those names to DNS form before the shared ASCII policy check.
    // Do not canonicalize ambiguous ASCII IP spellings before validation.
    for rule in value.net_hosts.iter_mut().chain(&mut value.tcp_targets) {
        if !rule.host.is_ascii() {
            let (prefix, name) = rule
                .host
                .strip_prefix("*.")
                .map_or(("", rule.host.as_str()), |name| ("*.", name));
            let Host::Domain(domain) = Host::parse(name).map_err(|_| ErrorCode::InvalidArgument)?
            else {
                return Err(ErrorCode::InvalidArgument);
            };
            rule.host = format!("{prefix}{domain}");
        }
    }
    iris_api::v2::manifest::validate_network_declaration(value)
        .map_err(|_| ErrorCode::InvalidArgument)?;
    for rule in &mut value.net_hosts {
        normalize_rule(rule, false)?;
    }
    for rule in &mut value.tcp_targets {
        normalize_rule(rule, true)?;
    }
    value.public_ports.sort_unstable();
    value.public_ports.dedup();
    Ok(())
}

pub(crate) fn validate_headers(headers: &[(String, String)]) -> Result<(), ErrorCode> {
    validate_header_pairs(headers.iter().map(|(k, v)| (k.as_str(), v.as_str()))).map_err(
        |(_name, kind)| match kind {
            HeaderValidationError::QuotaExceeded => ErrorCode::QuotaExceeded,
            HeaderValidationError::InvalidName | HeaderValidationError::InvalidValue => {
                ErrorCode::InvalidArgument
            }
            HeaderValidationError::ForbiddenHeader => ErrorCode::Denied,
        },
    )
}

pub(crate) fn is_non_public_transfer_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(v4)) => address_kind(IpAddr::V4(v4)) != AddressKind::Public,
        Some(Host::Ipv6(v6)) => address_kind(IpAddr::V6(v6)) != AddressKind::Public,
        Some(Host::Domain(domain)) => {
            let d = domain.trim_end_matches('.').to_ascii_lowercase();
            d.is_empty()
                || d == "localhost"
                || d.ends_with(".localhost")
                || d.ends_with(".local")
                || d.ends_with(".internal")
                || !d.contains('.')
        }
        None => true,
    }
}

pub(crate) fn has_forbidden_encoded_path_chars(path: &str) -> bool {
    let bytes = path.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return true;
            }
            let Some(hi) = (bytes[i + 1] as char).to_digit(16) else {
                return true;
            };
            let Some(lo) = (bytes[i + 2] as char).to_digit(16) else {
                return true;
            };
            let decoded = ((hi << 4) | lo) as u8;
            if matches!(decoded, b'.' | b'/' | b'\\' | 0x00..=0x1f | 0x7f) {
                return true;
            }
            i += 3;
            continue;
        }
        i += 1;
    }
    false
}

fn has_raw_dot_segments(raw_path: &str) -> bool {
    raw_path.split('/').any(|seg| seg == "." || seg == "..")
}

fn is_whatwg_numeric_label(label: &str) -> bool {
    if label.is_empty() {
        return false;
    }
    if label.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if label.len() >= 2 && (label.starts_with("0x") || label.starts_with("0X")) {
        return label[2..].bytes().all(|b| b.is_ascii_hexdigit());
    }
    false
}

/// Canonicalizes and validates a `HostMediated` subtitle transfer URL under the
/// strict public-HTTPS host policy (strips default `:443`, validates IPv6 and
/// RFC 1035 DNS labels, rejects non-public/loopback hosts and dot/percent traversal).
pub(crate) fn normalize_subtitle_transfer_url(raw: &str) -> Result<Url, ErrorCode> {
    if raw.is_empty()
        || raw.len() > 2048
        || raw
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7f || matches!(b, b'@' | b'\\' | b'#' | b'*'))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    let mut url = Url::parse(raw).map_err(|_| ErrorCode::InvalidArgument)?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(ErrorCode::Denied);
    }
    if url.scheme() != "https" || url.host_str().is_none() || url.port_or_known_default() == Some(0)
    {
        return Err(ErrorCode::Denied);
    }
    let raw_after_scheme = raw.strip_prefix("https://").ok_or(ErrorCode::Denied)?;
    let (raw_authority, raw_path_and_query) = match raw_after_scheme.find(['/', '?']) {
        Some(idx) => (&raw_after_scheme[..idx], &raw_after_scheme[idx..]),
        None => (raw_after_scheme, ""),
    };
    let raw_host = if raw_authority.starts_with('[') {
        raw_authority
            .split(']')
            .next()
            .and_then(|s| s.strip_prefix('['))
            .ok_or(ErrorCode::InvalidArgument)?
    } else {
        raw_authority
            .rsplit_once(':')
            .map_or(raw_authority, |(h, _)| h)
    };
    let raw_host_trimmed = raw_host.trim_end_matches('.');
    if !raw_authority.starts_with('[')
        && raw_host_trimmed.parse::<std::net::Ipv4Addr>().is_err()
        && raw_host_trimmed
            .rsplit('.')
            .next()
            .is_some_and(is_whatwg_numeric_label)
    {
        return Err(ErrorCode::InvalidArgument);
    }
    let raw_path = raw_path_and_query.split('?').next().unwrap_or("");
    if has_raw_dot_segments(raw_path) || has_forbidden_encoded_path_chars(raw_path) {
        return Err(ErrorCode::Denied);
    }
    let host = normalize_host(url.host_str().ok_or(ErrorCode::InvalidArgument)?)?;
    let formatted_host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    url.set_host(Some(&formatted_host))
        .map_err(|_| ErrorCode::InvalidArgument)?;
    if url.port() == Some(443) {
        let _ = url.set_port(None);
    }
    if is_non_public_transfer_host(&url) {
        return Err(ErrorCode::Denied);
    }
    if has_forbidden_encoded_path_chars(url.path()) {
        return Err(ErrorCode::Denied);
    }
    Ok(url)
}

/// Validates and canonicalizes a declared [`SubtitleTransferSpec`] into its single
/// host-approved form. Rejects non-public/loopback/malformed/traversal endpoints
/// and endpoints that collide after canonicalization (e.g. `:443` vs default port).
pub(crate) fn canonicalize_subtitle_transfer_spec(
    spec: &SubtitleTransferSpec,
) -> Result<SubtitleTransferSpec, ErrorCode> {
    spec.validate().map_err(|_| ErrorCode::InvalidArgument)?;
    match spec.mode {
        SubtitleTransferMode::LocalOnly => Ok(SubtitleTransferSpec {
            mode: SubtitleTransferMode::LocalOnly,
            endpoints: Vec::new(),
            max_payload_bytes: spec.max_payload_bytes,
            disclosure: spec.disclosure.clone(),
        }),
        SubtitleTransferMode::HostMediated => {
            let mut seen = BTreeSet::new();
            let mut endpoints = Vec::with_capacity(spec.endpoints.len());
            for ep in &spec.endpoints {
                let canonical = normalize_subtitle_transfer_url(ep)?.to_string();
                if !seen.insert(canonical.clone()) {
                    return Err(ErrorCode::InvalidArgument);
                }
                endpoints.push(canonical);
            }
            Ok(SubtitleTransferSpec {
                mode: SubtitleTransferMode::HostMediated,
                endpoints,
                max_payload_bytes: spec.max_payload_bytes,
                disclosure: spec.disclosure.clone(),
            })
        }
    }
}

pub(crate) fn canonicalize_optional_subtitle_transfer(
    spec: Option<&SubtitleTransferSpec>,
) -> Result<Option<SubtitleTransferSpec>, ErrorCode> {
    spec.map(canonicalize_subtitle_transfer_spec).transpose()
}

/// Returns `true` iff rolling back to `prev` never widens subtitle transfer mode,
/// outbound destination endpoints, or payload byte limit relative to `current`.
pub(crate) fn subtitle_transfer_is_subset(
    prev: Option<&SubtitleTransferSpec>,
    current: Option<&SubtitleTransferSpec>,
) -> bool {
    let Some(prev) = prev else {
        return true;
    };
    let Some(current) = current else {
        return false;
    };
    let (Ok(prev), Ok(current)) = (
        canonicalize_subtitle_transfer_spec(prev),
        canonicalize_subtitle_transfer_spec(current),
    ) else {
        return false;
    };
    if prev.mode != current.mode {
        return false;
    }
    let prev_limit = prev
        .max_payload_bytes
        .unwrap_or(SUBTITLE_TRANSFER_MAX_PAYLOAD_BYTES);
    let cur_limit = current
        .max_payload_bytes
        .unwrap_or(SUBTITLE_TRANSFER_MAX_PAYLOAD_BYTES);
    if prev_limit > cur_limit {
        return false;
    }
    match prev.mode {
        SubtitleTransferMode::LocalOnly => true,
        SubtitleTransferMode::HostMediated => {
            let cur_set: BTreeSet<&str> = current.endpoints.iter().map(String::as_str).collect();
            prev.endpoints
                .iter()
                .all(|ep| cur_set.contains(ep.as_str()))
        }
    }
}
