use super::{Id, WireU64, stream::RemoteResource};
use crate::{Color, OverlayNode};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "layout", rename_all = "snake_case", deny_unknown_fields)]
pub enum CueLayout {
    Scroll,
    Top,
    Bottom,
    Positioned { x: f32, y: f32 },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "content", rename_all = "snake_case", deny_unknown_fields)]
pub enum CueContent {
    Text {
        text: String,
        size: u16,
        color: Color,
        #[serde(default)]
        bold: bool,
        #[serde(default)]
        opacity: Option<f32>,
        #[serde(default)]
        bg: Option<Color>,
    },
    /// Only passive vector nodes are permitted; interactive Button is rejected.
    Vector { nodes: Vec<OverlayNode> },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimedCue {
    pub id: String,
    pub start_ms: WireU64,
    pub duration_ms: WireU64,
    pub layout: CueLayout,
    pub content: CueContent,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayWindow {
    pub revision: Id,
    pub start_ms: WireU64,
    pub end_ms: WireU64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeMarker {
    pub id: String,
    pub position_ms: WireU64,
    pub label: String,
    pub color: Option<ColorLabel>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorLabel {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Purple,
    Gray,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "edit", rename_all = "snake_case", deny_unknown_fields)]
pub enum AnnotationEdit {
    Rating { rating: u8 },
    Color { color: Option<ColorLabel> },
    UpsertMarker { marker: TimeMarker },
    RemoveMarker { id: String },
}

/// One selected item's metadata, with at most 32 markers per page. No media URI
/// or local path is disclosed through the annotations capability.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnnotationPage {
    pub index: u32,
    pub rating: u8,
    pub color: Option<ColorLabel>,
    pub markers: Vec<TimeMarker>,
    pub next_marker: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum EnhancementResource {
    Remote { request: RemoteResource },
    Artifact { handle: Id },
    Blob { blob: Id },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleFormat {
    SubRip,
    WebVtt,
    Ass,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chapter {
    pub start_ms: WireU64,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivitySample {
    /// Start of an observation bucket in media time, strictly increasing.
    pub start_ms: WireU64,
    pub count: u32,
    pub likes: u32,
    /// A representative public comment, one line, at most 96 UTF-8 bytes.
    pub preview: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeatRange {
    pub start_ms: WireU64,
    pub end_ms: WireU64,
    /// Relative intensity, 0..=100. The host chooses presentation colors.
    pub intensity: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkipRange {
    pub start_ms: WireU64,
    pub end_ms: WireU64,
    pub label: String,
}

pub const SUBTITLE_TRANSFER_MAX_ENDPOINTS: usize = 8;
pub const SUBTITLE_TRANSFER_MAX_PAYLOAD_BYTES: u32 = super::CHUNK_LIMIT as u32;
/// Maximum byte length of the UTF-8 request template blob in `HostCommand::ExecuteScopedSubtitleTransfer`.
pub const SUBTITLE_TEMPLATE_MAX_BYTES: usize = super::MESSAGE_LIMIT;
/// Host-substituted placeholder token replaced with the source subtitle text during
/// `SubtitleTransferMode::HostMediated` execution.
pub const SUBTITLE_TEMPLATE_PLACEHOLDER: &str = "{{subtitle}}";

/// Subtitle translation egress boundary declared in [`super::Manifest::subtitle_transfer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleTransferMode {
    /// Translation executes strictly locally without external network egress.
    LocalOnly,
    /// Subtitle text egress is mediated exclusively by the host to declared HTTPS endpoints
    /// after explicit user consent.
    HostMediated,
}

/// Declares how a `subtitle_translate` plugin handles subtitle text transfer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitleTransferSpec {
    pub mode: SubtitleTransferMode,
    /// Allowed HTTPS endpoints when `mode == HostMediated` (must be empty for `LocalOnly`).
    #[serde(default)]
    pub endpoints: Vec<String>,
    /// Optional per-transfer payload limit in bytes (`1..=CHUNK_LIMIT`).
    #[serde(default)]
    pub max_payload_bytes: Option<u32>,
    /// Optional human-readable disclosure or locale key explaining remote transfer scope.
    #[serde(default)]
    pub disclosure: Option<String>,
}

impl SubtitleTransferSpec {
    pub fn validate(&self) -> Result<(), &'static str> {
        if let Some(limit) = self.max_payload_bytes
            && (limit == 0 || limit > SUBTITLE_TRANSFER_MAX_PAYLOAD_BYTES)
        {
            return Err("invalid subtitle_transfer max_payload_bytes");
        }
        if let Some(disclosure) = &self.disclosure
            && (disclosure.trim().is_empty()
                || disclosure.len() > 512
                || crate::manifest::has_disallowed_text_char(disclosure))
        {
            return Err("invalid subtitle_transfer disclosure");
        }
        match self.mode {
            SubtitleTransferMode::LocalOnly => {
                if !self.endpoints.is_empty() {
                    return Err("local_only subtitle_transfer cannot declare endpoints");
                }
            }
            SubtitleTransferMode::HostMediated => {
                if self.endpoints.is_empty()
                    || self.endpoints.len() > SUBTITLE_TRANSFER_MAX_ENDPOINTS
                {
                    return Err("host_mediated subtitle_transfer requires 1..=8 endpoints");
                }
                let mut seen = std::collections::BTreeSet::new();
                for ep in &self.endpoints {
                    let Some(norm) = normalize_https_endpoint(ep) else {
                        return Err("invalid host_mediated subtitle_transfer endpoint");
                    };
                    if !seen.insert(norm) {
                        return Err("duplicate subtitle_transfer endpoint");
                    }
                }
            }
        }
        Ok(())
    }
}

fn parse_https_port(port_str: &str) -> Option<Option<u16>> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port_str.parse().ok()?;
    if port == 0 {
        return None;
    }
    Some((port != 443).then_some(port))
}

fn is_public_ip(address: std::net::IpAddr) -> bool {
    match address.to_canonical() {
        std::net::IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !ip.is_loopback()
                && !ip.is_private()
                && !(a == 100 && (64..=127).contains(&b))
                && a != 0
                && a < 224
                && !ip.is_link_local()
                && !(a == 192 && b == 0 && (c == 0 || c == 2))
                && !(a == 192 && b == 88 && c == 99)
                && !(a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
                && !(a == 203 && b == 0 && c == 113)
        }
        std::net::IpAddr::V6(ip) => {
            let [a, b, _, _, _, _, _, _] = ip.segments();
            !ip.is_loopback()
                && !ip.is_unique_local()
                && (a & 0xe000) == 0x2000
                && a != 0x2002
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
                && !(a == 0x3fff && b < 0x1000)
        }
    }
}

pub(crate) fn is_public_domain(domain_lower: &str) -> bool {
    !domain_lower.is_empty()
        && domain_lower.contains('.')
        && domain_lower != "localhost"
        && !domain_lower.ends_with(".localhost")
        && !domain_lower.ends_with(".local")
        && !domain_lower.ends_with(".internal")
}

/// Returns `true` if `path` contains malformed percent-encoding or percent-encoded
/// path traversal / control bytes (`.`, `/`, `\`, `0x00..=0x1f`, `0x7f`).
pub fn has_forbidden_encoded_path_chars(path: &str) -> bool {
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

fn normalize_https_endpoint(raw: &str) -> Option<String> {
    if raw.len() > 256 || !raw.is_ascii() {
        return None;
    }
    if raw
        .bytes()
        .any(|b| b <= 0x20 || b == 0x7f || matches!(b, b'@' | b'\\' | b'#' | b'*'))
    {
        return None;
    }
    let rest = raw.strip_prefix("https://")?;
    if rest.is_empty() {
        return None;
    }
    let split_idx = rest
        .bytes()
        .position(|b| b == b'/' || b == b'?')
        .unwrap_or(rest.len());
    let authority = &rest[..split_idx];
    let suffix = &rest[split_idx..];
    if authority.is_empty() {
        return None;
    }
    let path_part = suffix.split('?').next().unwrap_or("");
    if has_forbidden_encoded_path_chars(path_part)
        || path_part.split('/').any(|seg| matches!(seg, "." | ".."))
    {
        return None;
    }

    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (ipv6_raw, after) = bracketed.split_once(']')?;
        let ipv6: std::net::Ipv6Addr = ipv6_raw.parse().ok()?;
        if !is_public_ip(std::net::IpAddr::V6(ipv6)) {
            return None;
        }
        let port = if after.is_empty() {
            None
        } else {
            parse_https_port(after.strip_prefix(':')?)?
        };
        (format!("[{ipv6}]"), port)
    } else {
        if authority.contains(['[', ']']) {
            return None;
        }
        let (host_raw, port) = match authority.rsplit_once(':') {
            Some((h, p_str)) => {
                if h.contains(':') {
                    return None;
                }
                (h, parse_https_port(p_str)?)
            }
            None => (authority, None),
        };
        if let Ok(ipv4) = host_raw.parse::<std::net::Ipv4Addr>() {
            if !is_public_ip(std::net::IpAddr::V4(ipv4)) {
                return None;
            }
            (ipv4.to_string(), port)
        } else {
            if !super::manifest::is_valid_dns_domain(host_raw) {
                return None;
            }
            let lower = host_raw.to_ascii_lowercase();
            if !is_public_domain(&lower) {
                return None;
            }
            (lower, port)
        }
    };

    let mut out = String::from("https://");
    out.push_str(&host);
    if let Some(p) = port {
        out.push(':');
        out.push_str(&p.to_string());
    }
    if path_part.is_empty() {
        out.push('/');
    }
    out.push_str(suffix);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{SubtitleTransferMode, SubtitleTransferSpec, normalize_https_endpoint};

    #[test]
    fn normalize_https_endpoint_strips_default_port_validates_ipv6_dns_public_and_path() {
        // Default :443 stripped and bare origin canonicalized with trailing slash.
        assert_eq!(
            normalize_https_endpoint("https://API.Example.COM:443/v1/translate"),
            Some("https://api.example.com/v1/translate".into())
        );
        assert_eq!(
            normalize_https_endpoint("https://api.example.com/v1/translate"),
            Some("https://api.example.com/v1/translate".into())
        );
        assert_eq!(
            normalize_https_endpoint("https://api.example.com:443"),
            Some("https://api.example.com/".into())
        );
        assert_eq!(
            normalize_https_endpoint("https://api.example.com/"),
            Some("https://api.example.com/".into())
        );
        assert_eq!(
            normalize_https_endpoint("https://api.example.com:8443/v1?next=%2fok"),
            Some("https://api.example.com:8443/v1?next=%2fok".into())
        );

        // Public IPv4 and canonicalized public IPv6 pass; default :443 stripped.
        assert_eq!(
            normalize_https_endpoint("https://1.1.1.1:443/v1"),
            Some("https://1.1.1.1/v1".into())
        );
        assert_eq!(
            normalize_https_endpoint("https://[2606:4700:4700:0:0:0:0:1111]:443/v1"),
            Some("https://[2606:4700:4700::1111]/v1".into())
        );

        // Duplicate detection catches :443 vs implicit 443 and non-compressed IPv6 duplicates.
        let dup_443 = SubtitleTransferSpec {
            mode: SubtitleTransferMode::HostMediated,
            endpoints: vec![
                "https://api.example.com/v1".into(),
                "https://api.example.com:443/v1".into(),
            ],
            max_payload_bytes: None,
            disclosure: None,
        };
        assert!(dup_443.validate().is_err());

        let dup_ipv6 = SubtitleTransferSpec {
            mode: SubtitleTransferMode::HostMediated,
            endpoints: vec![
                "https://[2606:4700:4700::1111]/v1".into(),
                "https://[2606:4700:4700:0:0:0:0:1111]:443/v1".into(),
            ],
            max_payload_bytes: None,
            disclosure: None,
        };
        assert!(dup_ipv6.validate().is_err());

        // Malformed IPv6, invalid DNS labels, numeric TLDs, non-public/loopback hosts, and
        // encoded/raw path traversal are all rejected.
        for bad in [
            "http://api.example.com/v1",
            "https://[::::]/v1",
            "https://[::1]/v1",
            "https://[fe80::1]/v1",
            "https://[fd00::1]/v1",
            "https://[::ffff:127.0.0.1]/v1",
            "https://[2001:db8::1]/v1",
            "https://[64:ff9b::101:101]/v1",
            "https://127.0.0.1/v1",
            "https://127.0.0.1:8443/v1",
            "https://10.0.0.1/v1",
            "https://192.168.1.1/v1",
            "https://100.64.0.1/v1",
            "https://169.254.169.254/latest",
            "https://198.18.0.1/v1",
            "https://localhost/v1",
            "https://sub.localhost/v1",
            "https://nas.local/v1",
            "https://svc.internal/v1",
            "https://intranet/v1",
            "https://---/v1",
            "https://-bad.example.com/v1",
            "https://bad-.example.com/v1",
            "https://api.example.com./v1",
            "https://0x7f000001/v1",
            "https://2130706433/v1",
            "https://api.example.com:+443/v1",
            "https://api.example.com:0/v1",
            "https://api.example.com/v1/%2e%2e/secret",
            "https://api.example.com/v1/%2E/secret",
            "https://api.example.com/v1/%2f/secret",
            "https://api.example.com/v1/%5c/secret",
            "https://api.example.com/v1/%00/secret",
            "https://api.example.com/v1/%ZZ/secret",
            "https://api.example.com/v1/../secret",
            "https://api.example.com/v1/.",
        ] {
            assert_eq!(
                normalize_https_endpoint(bad),
                None,
                "expected rejection for endpoint: {bad}"
            );
        }
    }
}

/// A single host-indexed transcript. The blob contains strict JSON segments.
pub const TIMED_TEXT_MAX_BYTES: usize = 512 * 1024;
pub const TIMED_TEXT_MAX_SEGMENTS: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimedTextSegment {
    pub segment_id: String,
    pub start_ms: WireU64,
    pub end_ms: WireU64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation: Option<String>,
}
