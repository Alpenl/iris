//! Bounded remote HLS media-playlist conversion policy over `iris_base::net::hls`.
//! Only known tags and explicitly bound local resources survive conversion.
use crate::stream::{
    manifest::{INPUT_LIMIT, RESOURCE_LIMIT, logical},
    range::decimal,
};
use iris_api::v2::{
    ErrorCode, WireU64,
    stream::{
        ByteRange, HlsKey, HlsSegment, HlsTrack, ResourceExtension, ResourceKind, ResourceSpan,
        TrackKind,
    },
};
use iris_base::net::hls::{
    AttributeOptions, HlsError, HlsLine, HlsLineOptions, parse_attribute_map, parse_byterange,
    parse_extinf, parse_hex_iv_128, parse_lines, parse_version,
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const fn map_hls_error(err: HlsError) -> ErrorCode {
    match err {
        HlsError::InvalidSyntax(_) => ErrorCode::InvalidArgument,
        HlsError::NumberInvalid(_) => ErrorCode::RangeInvalid,
        HlsError::QuotaExceeded(_) => ErrorCode::QuotaExceeded,
        HlsError::Unsupported(_) => ErrorCode::Unsupported,
    }
}

struct MediaParser<F> {
    kind: TrackKind,
    fragmented: bool,
    bind: F,
    track: HlsTrack,
    seg_init_keys: Vec<Option<HlsKey>>,
    seen: BTreeSet<&'static str>,
    target: Option<u64>,
    duration: Option<u64>,
    range: Option<(u64, Option<u64>)>,
    init: Option<ResourceSpan>,
    init_key: Option<HlsKey>,
    key: Option<(String, Option<String>)>,
    discontinuity: bool,
    ended: bool,
}

impl<F> MediaParser<F>
where
    F: FnMut(&str, ResourceKind, ResourceExtension) -> Result<String, ErrorCode>,
{
    fn new(kind: TrackKind, fragmented: bool, bind: F) -> Self {
        Self {
            kind,
            fragmented,
            bind,
            track: HlsTrack {
                id: "media".into(),
                kind,
                group: None,
                label: "Media".into(),
                lang: None,
                codec: None,
                default: true,
                sequence: WireU64(0),
                discontinuity_sequence: WireU64(0),
                segments: Vec::new(),
            },
            seg_init_keys: Vec::new(),
            seen: BTreeSet::new(),
            target: None,
            duration: None,
            range: None,
            init: None,
            init_key: None,
            key: None,
            discontinuity: false,
            ended: false,
        }
    }

    fn push_segment(&mut self, uri_ref: &str) -> Result<(), ErrorCode> {
        if self.track.segments.len() >= RESOURCE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        let (res_kind, res_ext) = match self.kind {
            TrackKind::Subtitle => (ResourceKind::Subtitle, ResourceExtension::Vtt),
            _ => (
                ResourceKind::Media,
                if self.fragmented {
                    ResourceExtension::M4s
                } else {
                    ResourceExtension::Ts
                },
            ),
        };
        let resource_id = (self.bind)(uri_ref, res_kind, res_ext)?;
        logical(&resource_id)?;
        let range = self.resolve_segment_range(&resource_id)?;
        let sequence = self
            .track
            .sequence
            .0
            .checked_add(self.track.segments.len() as u64)
            .ok_or(ErrorCode::RangeInvalid)?;
        self.seg_init_keys.push(self.init_key.clone());
        self.track.segments.push(HlsSegment {
            resource: ResourceSpan { resource_id, range },
            duration_ms: WireU64(self.duration.take().ok_or(ErrorCode::InvalidArgument)?),
            init: self.init.clone(),
            key: self.key.as_ref().map(|(resource_id, iv)| HlsKey {
                resource_id: resource_id.clone(),
                iv: iv.clone().unwrap_or_else(|| format!("{sequence:032x}")),
            }),
            discontinuity: std::mem::take(&mut self.discontinuity),
        });
        Ok(())
    }

    fn resolve_segment_range(&mut self, resource_id: &str) -> Result<Option<ByteRange>, ErrorCode> {
        let Some((len, offset)) = self.range.take() else {
            return Ok(None);
        };
        let offset = match offset {
            Some(n) => n,
            None => {
                let previous = self
                    .track
                    .segments
                    .last()
                    .filter(|s| s.resource.resource_id == resource_id)
                    .ok_or(ErrorCode::RangeInvalid)?;
                let prev_range = previous
                    .resource
                    .range
                    .as_ref()
                    .ok_or(ErrorCode::RangeInvalid)?;
                range_end(prev_range)?
            }
        };
        let range = ByteRange {
            offset: WireU64(offset),
            len: WireU64(len),
        };
        range_end(&range)?;
        Ok(Some(range))
    }

    fn handle_header_tag(
        &mut self,
        name: &'static str,
        value: Option<&str>,
    ) -> Result<(), ErrorCode> {
        if !self.seen.insert(name) || !self.track.segments.is_empty() {
            return Err(ErrorCode::InvalidArgument);
        }
        let value = value.ok_or(ErrorCode::InvalidArgument)?;
        match name {
            "#EXT-X-VERSION" => {
                parse_version(value).map_err(map_hls_error)?;
            }
            // Discard validated cache and start hints. The player selects the
            // live edge from the locally rewritten window.
            "#EXT-X-ALLOW-CACHE" => {
                if !matches!(value, "YES" | "NO") {
                    return Err(ErrorCode::InvalidArgument);
                }
            }
            "#EXT-X-START" => validate_start(value)?,
            "#EXT-X-TARGETDURATION" => {
                let n = decimal(value)?;
                if n == 0 || n > 86400 {
                    return Err(ErrorCode::InvalidArgument);
                }
                self.target = Some(n);
            }
            "#EXT-X-MEDIA-SEQUENCE" => self.track.sequence = WireU64(decimal(value)?),
            "#EXT-X-DISCONTINUITY-SEQUENCE" => {
                self.track.discontinuity_sequence = WireU64(decimal(value)?);
            }
            _ => {
                if !matches!(value, "VOD" | "EVENT") {
                    return Err(ErrorCode::InvalidArgument);
                }
            }
        }
        Ok(())
    }

    fn handle_map_tag(&mut self, value: Option<&str>) -> Result<(), ErrorCode> {
        let mut attrs = attributes(value.ok_or(ErrorCode::InvalidArgument)?)?;
        let uri = take(&mut attrs, "URI", true)?;
        let resource_id = (self.bind)(&uri, ResourceKind::Init, ResourceExtension::Mp4)?;
        logical(&resource_id)?;
        let range = match attrs.remove("BYTERANGE") {
            Some((v, true)) => {
                let (len, offset) = parse_byterange(&v).map_err(map_hls_error)?;
                Some(ByteRange {
                    len: WireU64(len),
                    offset: WireU64(offset.ok_or(ErrorCode::RangeInvalid)?),
                })
            }
            Some((_, false)) => return Err(ErrorCode::InvalidArgument),
            None => None,
        };
        if !attrs.is_empty() {
            return Err(ErrorCode::Unsupported);
        }
        let init_key = match &self.key {
            None => None,
            Some((key_res_id, Some(iv))) => Some(HlsKey {
                resource_id: key_res_id.clone(),
                iv: iv.clone(),
            }),
            // RFC 8216 §4.3.2.5 requires an explicit IV when EXT-X-KEY applies to EXT-X-MAP.
            Some((_, None)) => return Err(ErrorCode::InvalidArgument),
        };
        self.init = Some(ResourceSpan { resource_id, range });
        self.init_key = init_key;
        Ok(())
    }

    fn handle_key_tag(&mut self, value: Option<&str>) -> Result<(), ErrorCode> {
        let mut attrs = attributes(value.ok_or(ErrorCode::InvalidArgument)?)?;
        let method = take(&mut attrs, "METHOD", false)?;
        self.key = if method == "NONE" {
            None
        } else {
            if method != "AES-128" {
                return Err(ErrorCode::Unsupported);
            }
            let uri = take(&mut attrs, "URI", true)?;
            let resource_id = (self.bind)(&uri, ResourceKind::Key, ResourceExtension::Key)?;
            logical(&resource_id)?;
            let iv = attrs
                .remove("IV")
                .map(|(v, quoted)| {
                    parse_hex_iv_128(&v, quoted)
                        .map(str::to_owned)
                        .map_err(map_hls_error)
                })
                .transpose()?;
            for (k, expected) in [("KEYFORMAT", "identity"), ("KEYFORMATVERSIONS", "1")] {
                if let Some((v, quoted)) = attrs.remove(k)
                    && (!quoted || v != expected)
                {
                    return Err(ErrorCode::Unsupported);
                }
            }
            Some((resource_id, iv))
        };
        if !attrs.is_empty() {
            return Err(ErrorCode::Unsupported);
        }
        Ok(())
    }

    fn handle_tag(&mut self, name: &str, value: Option<&str>) -> Result<(), ErrorCode> {
        match name {
            "#EXT-X-VERSION" => self.handle_header_tag("#EXT-X-VERSION", value),
            "#EXT-X-TARGETDURATION" => self.handle_header_tag("#EXT-X-TARGETDURATION", value),
            "#EXT-X-MEDIA-SEQUENCE" => self.handle_header_tag("#EXT-X-MEDIA-SEQUENCE", value),
            "#EXT-X-DISCONTINUITY-SEQUENCE" => {
                self.handle_header_tag("#EXT-X-DISCONTINUITY-SEQUENCE", value)
            }
            "#EXT-X-PLAYLIST-TYPE" => self.handle_header_tag("#EXT-X-PLAYLIST-TYPE", value),
            "#EXT-X-ALLOW-CACHE" => self.handle_header_tag("#EXT-X-ALLOW-CACHE", value),
            "#EXT-X-START" => self.handle_header_tag("#EXT-X-START", value),
            // Bilibili diagnostic metadata has no URI or playback semantics.
            "#EXT-BILI-AUX" => {
                let mut fields = value.ok_or(ErrorCode::InvalidArgument)?.split('|');
                let hex = |s: &str| {
                    (1..=16).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
                };
                if !fields.next().is_some_and(hex)
                    || !matches!(fields.next(), Some("K" | "N"))
                    || !fields.next().is_some_and(hex)
                    || !fields.next().is_some_and(hex)
                    || fields.next().is_some()
                {
                    return Err(ErrorCode::InvalidArgument);
                }
                Ok(())
            }
            "#EXTINF" => {
                if self.duration.is_some() {
                    return Err(ErrorCode::InvalidArgument);
                }
                let raw = value.ok_or(ErrorCode::InvalidArgument)?;
                let (ms, _) = parse_extinf(raw, Some(256)).map_err(map_hls_error)?;
                self.duration = Some(ms);
                Ok(())
            }
            "#EXT-X-BYTERANGE" => {
                if self.range.is_some() {
                    return Err(ErrorCode::InvalidArgument);
                }
                let raw = value.ok_or(ErrorCode::InvalidArgument)?;
                self.range = Some(parse_byterange(raw).map_err(map_hls_error)?);
                Ok(())
            }
            "#EXT-X-MAP" => self.handle_map_tag(value),
            "#EXT-X-KEY" => self.handle_key_tag(value),
            "#EXT-X-DISCONTINUITY" => {
                if value.is_some() || self.discontinuity {
                    return Err(ErrorCode::InvalidArgument);
                }
                self.discontinuity = true;
                Ok(())
            }
            "#EXT-X-ENDLIST" => {
                if value.is_some() {
                    return Err(ErrorCode::InvalidArgument);
                }
                self.ended = true;
                Ok(())
            }
            "#EXT-X-INDEPENDENT-SEGMENTS" => {
                if value.is_some() || !self.seen.insert("#EXT-X-INDEPENDENT-SEGMENTS") {
                    return Err(ErrorCode::InvalidArgument);
                }
                Ok(())
            }
            _ => Err(ErrorCode::Unsupported),
        }
    }

    fn finish(self) -> Result<(HlsTrack, Vec<Option<HlsKey>>, bool), ErrorCode> {
        let target = self.target.ok_or(ErrorCode::InvalidArgument)?;
        if self.duration.is_some()
            || self.range.is_some()
            || self.discontinuity
            || self.track.segments.is_empty()
            || self
                .track
                .segments
                .iter()
                // RFC 8216 §4.3.3.1 compares durations rounded to the nearest second.
                // Parsed durations are bounded to 24 hours, so adding 500 is safe.
                .any(|s| (s.duration_ms.0 + 500) / 1000 > target)
        {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok((self.track, self.seg_init_keys, !self.ended))
    }
}

#[cfg(test)]
pub(crate) fn parse_media(
    text: &str,
    kind: TrackKind,
    bind: impl FnMut(&str, ResourceKind, ResourceExtension) -> Result<String, ErrorCode>,
) -> Result<(HlsTrack, bool), ErrorCode> {
    parse_media_detailed(text, kind, bind).map(|(track, _, live)| (track, live))
}

pub(super) fn parse_media_detailed(
    text: &str,
    kind: TrackKind,
    bind: impl FnMut(&str, ResourceKind, ResourceExtension) -> Result<String, ErrorCode>,
) -> Result<(HlsTrack, Vec<Option<HlsKey>>, bool), ErrorCode> {
    let lines =
        parse_lines(text, HlsLineOptions::strict_remote(INPUT_LIMIT)).map_err(map_hls_error)?;
    if lines.any_line_starts_with("#EXT-X-STREAM-INF:")
        || lines.any_line_starts_with("#EXT-X-MEDIA:")
    {
        return Err(ErrorCode::Unsupported);
    }
    let fragmented = lines.any_line_starts_with("#EXT-X-MAP:");
    let mut parser = MediaParser::new(kind, fragmented, bind);
    for item in lines {
        let line = item.map_err(map_hls_error)?;
        if matches!(line, HlsLine::Empty) {
            continue;
        }
        if parser.ended {
            return Err(ErrorCode::InvalidArgument);
        }
        match line {
            HlsLine::Empty => unreachable!(),
            HlsLine::Comment(_) => return Err(ErrorCode::Unsupported),
            HlsLine::Uri(uri_ref) => parser.push_segment(uri_ref)?,
            HlsLine::Tag { name, value, .. } => parser.handle_tag(name, value)?,
        }
    }
    parser.finish()
}

fn validate_start(value: &str) -> Result<(), ErrorCode> {
    let mut attrs = attributes(value)?;
    let offset = take(&mut attrs, "TIME-OFFSET", false)?;
    let unsigned = offset.strip_prefix('-').unwrap_or(&offset);
    if !unsigned.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        || !unsigned.parse::<f64>().is_ok_and(f64::is_finite)
    {
        return Err(ErrorCode::InvalidArgument);
    }
    if let Some((precise, quoted)) = attrs.remove("PRECISE")
        && (quoted || !matches!(precise.as_str(), "YES" | "NO"))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    if !attrs.is_empty() {
        return Err(ErrorCode::Unsupported);
    }
    Ok(())
}

fn range_end(range: &ByteRange) -> Result<u64, ErrorCode> {
    if range.len.0 == 0 {
        return Err(ErrorCode::RangeInvalid);
    }
    range
        .offset
        .0
        .checked_add(range.len.0)
        .ok_or(ErrorCode::RangeInvalid)
}

fn take(
    attrs: &mut BTreeMap<String, (String, bool)>,
    name: &str,
    quoted: bool,
) -> Result<String, ErrorCode> {
    let (value, q) = attrs.remove(name).ok_or(ErrorCode::InvalidArgument)?;
    if q != quoted {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(value)
}

pub(crate) fn attributes(input: &str) -> Result<BTreeMap<String, (String, bool)>, ErrorCode> {
    parse_attribute_map(input, AttributeOptions::STRICT_REMOTE).map_err(map_hls_error)
}
