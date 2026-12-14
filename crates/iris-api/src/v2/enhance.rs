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
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let end = bracketed.find(']')?;
        let ipv6 = &bracketed[..end];
        if ipv6.is_empty() || !ipv6.bytes().all(|b| b.is_ascii_hexdigit() || b == b':') {
            return None;
        }
        let after = &bracketed[end + 1..];
        let port = if after.is_empty() {
            None
        } else {
            let p_str = after.strip_prefix(':')?;
            let p: u16 = p_str.parse().ok()?;
            if p == 0 {
                return None;
            }
            Some(p)
        };
        (format!("[{}]", ipv6.to_ascii_lowercase()), port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let p: u16 = p_str.parse().ok()?;
        if p == 0 || !is_valid_https_host(h) {
            return None;
        }
        (h.to_ascii_lowercase(), Some(p))
    } else {
        if !is_valid_https_host(authority) {
            return None;
        }
        (authority.to_ascii_lowercase(), None)
    };

    let mut out = String::from("https://");
    out.push_str(&host);
    if let Some(p) = port {
        out.push(':');
        out.push_str(&p.to_string());
    }
    out.push_str(suffix);
    Some(out)
}

fn is_valid_https_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('.')
        && !host.ends_with('.')
        && !host.contains("..")
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}
