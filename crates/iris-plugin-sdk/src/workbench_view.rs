//! Ergonomic builders for declarative workbench decorative regions
//! (`HostCommand::SetWorkbenchRegion`) and host-mediated subtitle translation
//! (`HostCommand::ExecuteScopedSubtitleTransfer`, `HostCommand::SubmitTranslatedSubtitle`).

use crate::client::Host;
pub use iris_api::v2::enhance::{SUBTITLE_TEMPLATE_MAX_BYTES, SUBTITLE_TEMPLATE_PLACEHOLDER};
use iris_api::{
    Color, DecorNode,
    v2::{ErrorCode, Generation, HostCommand, Id, MESSAGE_LIMIT, enhance::SubtitleFormat},
};
use serde::Serialize;

/// Replaces a declared workbench `ViewNode::Region` with non-interactive [`DecorNode`]s.
pub fn set_workbench_region(
    region_id: impl Into<String>,
    generation: Generation,
    nodes: Vec<DecorNode>,
) -> HostCommand {
    HostCommand::SetWorkbenchRegion {
        region_id: region_id.into(),
        generation,
        nodes,
    }
}

/// Clears a declared workbench `ViewNode::Region`, restoring its declarative fallback nodes.
pub fn clear_workbench_region(region_id: impl Into<String>, generation: Generation) -> HostCommand {
    HostCommand::SetWorkbenchRegion {
        region_id: region_id.into(),
        generation,
        nodes: Vec::new(),
    }
}

/// Fluent builder for a non-interactive [`DecorNode`] list targeting a workbench `Region`.
pub struct DecorRegionBuilder {
    region_id: String,
    generation: Generation,
    nodes: Vec<DecorNode>,
}

impl DecorRegionBuilder {
    pub fn new(region_id: impl Into<String>, generation: Generation) -> Self {
        Self {
            region_id: region_id.into(),
            generation,
            nodes: Vec::new(),
        }
    }

    pub fn node(mut self, node: DecorNode) -> Self {
        self.nodes.push(node);
        self
    }

    #[allow(clippy::too_many_arguments)]
    pub fn line(
        self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        width: f32,
        color: Color,
        opacity: f32,
    ) -> Self {
        self.node(DecorNode::Line {
            x1,
            y1,
            x2,
            y2,
            width,
            color,
            opacity,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn arc(
        self,
        center: [f32; 2],
        radius: f32,
        start_deg: f32,
        sweep_deg: f32,
        width: f32,
        color: Color,
        opacity: f32,
    ) -> Self {
        self.node(DecorNode::Arc {
            center,
            radius,
            start_deg,
            sweep_deg,
            width,
            color,
            opacity,
        })
    }

    pub fn circle(
        self,
        center: [f32; 2],
        radius: f32,
        fill: Option<Color>,
        stroke: Option<Color>,
        width: f32,
        opacity: f32,
    ) -> Self {
        self.node(DecorNode::Circle {
            center,
            radius,
            fill,
            stroke,
            width,
            opacity,
        })
    }

    pub fn polyline(
        self,
        points: Vec<[f32; 2]>,
        width: f32,
        color: Color,
        closed: bool,
        opacity: f32,
    ) -> Self {
        self.node(DecorNode::Polyline {
            points,
            width,
            color,
            closed,
            opacity,
        })
    }

    pub fn build(self) -> Vec<DecorNode> {
        self.nodes
    }

    pub fn into_command(self) -> HostCommand {
        HostCommand::SetWorkbenchRegion {
            region_id: self.region_id,
            generation: self.generation,
            nodes: self.nodes,
        }
    }
}

/// Fluent builder for [`HostCommand::ExecuteScopedSubtitleTransfer`].
pub struct ScopedSubtitleTransferBuilder {
    request_id: Id,
    transfer_id: Id,
    endpoint: String,
    content_type: Option<String>,
    headers: Vec<(String, String)>,
}

impl ScopedSubtitleTransferBuilder {
    pub fn new(request_id: Id, transfer_id: Id, endpoint: impl Into<String>) -> Self {
        Self {
            request_id,
            transfer_id,
            endpoint: endpoint.into(),
            content_type: None,
            headers: Vec::new(),
        }
    }

    /// Constructs a `HostMediated` transfer builder directly from
    /// `HostEvent::SubtitleTranslateRequest { request_id, source_blob, .. }`.
    ///
    /// In `HostMediated` mode, subtitle plaintext never enters Wasm memory: `source_blob` is an
    /// opaque transfer reference ID (do **not** call `host.take_blob(source_blob)`). It is echoed
    /// back as `transfer_id`, while the payload template (`<= MESSAGE_LIMIT`, 64 KiB) carries
    /// [`SUBTITLE_TEMPLATE_PLACEHOLDER`] (`"{{subtitle}}"`) for host-side substitution.
    pub fn host_mediated(request_id: Id, source_blob: Id, endpoint: impl Into<String>) -> Self {
        Self::new(request_id, source_blob, endpoint)
    }

    /// Select the route by the index supplied with this particular request.
    /// The table must be in manifest order. Never guess a route on missing or stale input.
    pub fn for_route(
        request_id: Id,
        source_blob: Id,
        endpoint_index: Option<u8>,
        endpoints: &[&str],
    ) -> Result<Self, ErrorCode> {
        let endpoint = endpoint_index
            .and_then(|i| endpoints.get(usize::from(i)))
            .ok_or(ErrorCode::InvalidArgument)?;
        Ok(Self::host_mediated(request_id, source_blob, *endpoint))
    }

    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self
    }

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Allocates a host blob containing the UTF-8 request template (`<= MESSAGE_LIMIT`, 64 KiB)
    /// and returns `ExecuteScopedSubtitleTransfer`.
    pub fn into_command(
        self,
        host: &mut impl Host,
        payload: &[u8],
    ) -> Result<HostCommand, ErrorCode> {
        if payload.len() > MESSAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        let payload_blob = host.blob(payload)?;
        Ok(HostCommand::ExecuteScopedSubtitleTransfer {
            request_id: self.request_id,
            transfer_id: self.transfer_id,
            endpoint: self.endpoint,
            content_type: self.content_type,
            headers: self.headers,
            payload_blob,
        })
    }

    /// Encodes `body` as bounded JSON (`<= MESSAGE_LIMIT`, 64 KiB), sets `"application/json"` if
    /// no `content_type` was specified, allocates a host blob, and returns
    /// `HostCommand::ExecuteScopedSubtitleTransfer`.
    pub fn into_json_command<T: Serialize>(
        mut self,
        host: &mut impl Host,
        body: &T,
    ) -> Result<HostCommand, ErrorCode> {
        let encoded = crate::json::encode(body, MESSAGE_LIMIT)?;
        if self.content_type.is_none() {
            self.content_type = Some("application/json".into());
        }
        self.into_command(host, &encoded)
    }
}

/// Allocates a bounded payload template blob (`<= MESSAGE_LIMIT`, 64 KiB) and constructs
/// [`HostCommand::ExecuteScopedSubtitleTransfer`].
pub fn execute_scoped_subtitle_transfer(
    host: &mut impl Host,
    request_id: Id,
    transfer_id: Id,
    endpoint: impl Into<String>,
    content_type: Option<String>,
    headers: Vec<(String, String)>,
    payload: &[u8],
) -> Result<HostCommand, ErrorCode> {
    if payload.len() > MESSAGE_LIMIT {
        return Err(ErrorCode::QuotaExceeded);
    }
    let payload_blob = host.blob(payload)?;
    Ok(HostCommand::ExecuteScopedSubtitleTransfer {
        request_id,
        transfer_id,
        endpoint: endpoint.into(),
        content_type,
        headers,
        payload_blob,
    })
}

/// Allocates a UTF-8 subtitle blob and constructs [`HostCommand::SubmitTranslatedSubtitle`].
#[allow(clippy::too_many_arguments)]
pub fn submit_translated_subtitle(
    host: &mut impl Host,
    request_id: Id,
    media: Id,
    generation: Generation,
    label: impl Into<String>,
    lang: impl Into<String>,
    format: SubtitleFormat,
    text: &str,
) -> Result<HostCommand, ErrorCode> {
    let subtitle_blob = host.blob(text.as_bytes())?;
    Ok(HostCommand::SubmitTranslatedSubtitle {
        request_id,
        media,
        generation,
        label: label.into(),
        lang: lang.into(),
        format,
        subtitle_blob,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        DecorRegionBuilder, SUBTITLE_TEMPLATE_PLACEHOLDER, ScopedSubtitleTransferBuilder,
        clear_workbench_region, submit_translated_subtitle,
    };
    use crate::client::Host;
    use crate::testing::{
        MockHost, subtitle_transfer_completed_ok, subtitle_translate_request,
        subtitle_translate_request_host_mediated, workbench_region_request,
    };
    use iris_api::{
        Color,
        v2::{
            ErrorCode, Generation, HostCommand, HostEvent, Id, MESSAGE_LIMIT,
            enhance::SubtitleFormat,
        },
        validate_decor_nodes,
    };
    use serde_json::json;

    #[test]
    fn decor_region_and_subtitle_transfer_builders_roundtrip_with_mock_host() {
        let generation = Generation {
            media: Id(7),
            seek: Id(1),
            context: Id(2),
        };
        let req_ev =
            workbench_region_request("tonearm", 240.0, 240.0, generation, 12.5, 180.0, false);
        assert!(matches!(
            req_ev,
            HostEvent::WorkbenchRegionRequest { ref region_id, .. } if region_id == "tonearm"
        ));

        let cmd = DecorRegionBuilder::new("tonearm", generation)
            .line(120.0, 120.0, 180.0, 60.0, 3.0, Color::Accent, 1.0)
            .arc([120.0, 120.0], 90.0, 135.0, 135.0, 4.0, Color::White, 0.8)
            .circle([120.0, 120.0], 8.0, Some(Color::Accent), None, 1.0, 1.0)
            .polyline(
                vec![[10.0, 10.0], [20.0, 25.0], [30.0, 10.0]],
                1.5,
                Color::Muted,
                false,
                0.9,
            )
            .into_command();
        match &cmd {
            HostCommand::SetWorkbenchRegion {
                region_id, nodes, ..
            } => {
                assert_eq!(region_id, "tonearm");
                assert_eq!(nodes.len(), 4);
                assert!(validate_decor_nodes(nodes).is_ok());
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let clear = clear_workbench_region("tonearm", generation);
        assert!(matches!(
            clear,
            HostCommand::SetWorkbenchRegion { ref nodes, .. } if nodes.is_empty()
        ));

        let mut host = MockHost::default();
        let tr_ev = subtitle_translate_request(
            &mut host,
            Id(10),
            Id(7),
            generation,
            2,
            Some("en".into()),
            "zh-Hans",
            SubtitleFormat::SubRip,
            "1\n00:00:01,000 --> 00:00:03,000\nHello\n",
        );
        let source_blob = match tr_ev {
            HostEvent::SubtitleTranslateRequest { source_blob, .. } => source_blob,
            other => panic!("unexpected event: {other:?}"),
        };
        let source_bytes = host.take_blob(source_blob).unwrap();
        assert!(String::from_utf8(source_bytes).unwrap().contains("Hello"));

        let transfer_cmd = ScopedSubtitleTransferBuilder::new(
            Id(10),
            Id(1),
            "https://translate.example.com/v1/subtitles",
        )
        .header("Accept", "application/json")
        .into_json_command(&mut host, &json!({"target":"zh-Hans","text":"Hello"}))
        .unwrap();
        let transfer_blobs = host.detach_command_blobs(&[transfer_cmd]).unwrap();
        assert_eq!(transfer_blobs.len(), 1);
        assert!(
            String::from_utf8(transfer_blobs[0].1.clone())
                .unwrap()
                .contains("\"zh-Hans\"")
        );

        let response_json = r#"{"text":"你好"}"#.as_bytes();
        let done_ev = subtitle_transfer_completed_ok(&mut host, Id(10), Id(1), 200, response_json);
        let resp_blob = match done_ev {
            HostEvent::SubtitleTransferCompleted {
                response_blob: Some(id),
                ..
            } => id,
            other => panic!("unexpected event: {other:?}"),
        };
        assert_eq!(host.take_blob(resp_blob).unwrap(), response_json.to_vec());

        let submit_cmd = submit_translated_subtitle(
            &mut host,
            Id(10),
            Id(7),
            generation,
            "Chinese (Translated)",
            "zh-Hans",
            SubtitleFormat::SubRip,
            "1\n00:00:01,000 --> 00:00:03,000\n你好\n",
        )
        .unwrap();
        let sub_blobs = host.detach_command_blobs(&[submit_cmd]).unwrap();
        assert_eq!(sub_blobs.len(), 1);
        assert!(
            String::from_utf8(sub_blobs[0].1.clone())
                .unwrap()
                .contains("你好")
        );
        assert!(host.blobs.is_empty(), "all blobs must be consumed/detached");
    }

    #[test]
    fn route_selection_requires_an_in_range_manifest_index() {
        let endpoints = ["https://a.example/v1", "https://b.example/v2"];
        let select =
            |index| ScopedSubtitleTransferBuilder::for_route(Id(1), Id(2), index, &endpoints);
        assert_eq!(select(Some(1)).unwrap().endpoint, endpoints[1]);
        assert_eq!(select(Some(0)).unwrap().endpoint, endpoints[0]);
        assert!(select(None).is_err());
        assert!(select(Some(2)).is_err());
    }

    #[test]
    fn host_mediated_transfer_uses_opaque_ref_placeholder_and_64k_template_cap() {
        let generation = Generation {
            media: Id(9),
            seek: Id(1),
            context: Id(1),
        };
        let mut host = MockHost::default();
        let req_ev = subtitle_translate_request_host_mediated(
            &mut host,
            Id(42),
            Id(9),
            generation,
            1,
            Some("en".into()),
            "zh-Hans",
            SubtitleFormat::WebVtt,
        );
        let source_blob = match req_ev {
            HostEvent::SubtitleTranslateRequest { source_blob, .. } => source_blob,
            other => panic!("unexpected event: {other:?}"),
        };
        // HostMediated never exposes source plaintext as a guest-readable blob.
        assert!(!host.blobs.contains_key(&source_blob));

        // Build the scoped transfer WITHOUT calling take_blob(source_blob).
        let transfer_cmd = ScopedSubtitleTransferBuilder::host_mediated(
            Id(42),
            source_blob,
            "https://translate.example.com/v1/subtitles",
        )
        .header("Accept", "text/vtt")
        .into_json_command(
            &mut host,
            &json!({"target": "zh-Hans", "text": SUBTITLE_TEMPLATE_PLACEHOLDER}),
        )
        .unwrap();
        assert!(!host.taken_blobs.contains(&source_blob));
        match &transfer_cmd {
            HostCommand::ExecuteScopedSubtitleTransfer {
                request_id,
                transfer_id,
                content_type,
                ..
            } => {
                assert_eq!(*request_id, Id(42));
                assert_eq!(*transfer_id, source_blob);
                assert_eq!(content_type.as_deref(), Some("application/json"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
        let blobs = host.detach_command_blobs(&[transfer_cmd]).unwrap();
        assert_eq!(blobs.len(), 1);
        let template_json: serde_json::Value = serde_json::from_slice(&blobs[0].1).unwrap();
        assert_eq!(template_json["text"], "{{subtitle}}");

        // Attempting to read the opaque transfer ref fails with StaleHandle, matching host.
        assert_eq!(host.take_blob(source_blob), Err(ErrorCode::StaleHandle));

        // Templates exceeding MESSAGE_LIMIT (64 KiB) are rejected up front.
        let oversized = "x".repeat(MESSAGE_LIMIT + 1);
        let err = ScopedSubtitleTransferBuilder::host_mediated(
            Id(42),
            source_blob,
            "https://translate.example.com/v1/subtitles",
        )
        .into_json_command(&mut host, &json!({"text": oversized}))
        .unwrap_err();
        assert_eq!(err, ErrorCode::QuotaExceeded);
    }
}
