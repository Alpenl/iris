//! Pure bounded WebDAV parsing. All I/O is supplied asynchronously by the Iris SDK.
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use iris_plugin_sdk::api::{v2::ErrorCode, validate_single_line};
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::media::{self as library, Kind};
pub(super) const MAX_PROPFIND_XML_BYTES: usize = 32 * 1024 * 1024;
pub(super) const PROPFIND_REQUEST_XML: &[u8] = br#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:displayname/><d:resourcetype/><d:getcontentlength/><d:getlastmodified/></d:prop></d:propfind>
"#;

const fn build_segment_encode_set() -> AsciiSet {
    let extra = *b"\"#%/<>?[\\]^`{|}";
    let mut set = CONTROLS.add(b' ');
    let mut i = 0;
    while i < extra.len() {
        set = set.add(extra[i]);
        i += 1;
    }
    set
}
const PATH_SEGMENT_ENCODE_SET: &AsciiSet = &build_segment_encode_set();

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum WebDavAuth {
    #[default]
    None,
    Basic {
        username: String,
    },
    Bearer,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct WebDavConnection {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    #[serde(default)]
    pub base_path: String,
    #[serde(default)]
    pub auth: WebDavAuth,
    #[serde(default)]
    pub credential_key: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WebDavFolder {
    pub path: String,
    pub name: String,
    pub modified_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WebDavEntry {
    pub path: String,
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub modified_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WebDavSubtitle {
    pub path: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct WebDavListResult {
    pub path: String,
    pub parent_path: Option<String>,
    pub subfolders: Vec<WebDavFolder>,
    pub entries: Vec<WebDavEntry>,
    pub subtitles: Vec<WebDavSubtitle>,
}

impl WebDavListResult {
    pub(super) fn matching_subtitles(&self, video_name: &str) -> Vec<&WebDavSubtitle> {
        fn stem(name: &str) -> Option<&str> {
            Path::new(name).file_stem()?.to_str()
        }

        if self.subtitles.is_empty() {
            return Vec::new();
        }
        let Some(selected) = stem(video_name).map(str::to_lowercase) else {
            return Vec::new();
        };
        // Match against the whole directory, before search or paging. Containers
        // with the same stem share subtitles, but "Film 2" takes precedence over "Film".
        let videos: HashSet<_> = self
            .entries
            .iter()
            .filter(|entry| entry.kind == Kind::Video)
            .filter_map(|entry| stem(&entry.name))
            .map(str::to_lowercase)
            .collect();
        self.subtitles
            .iter()
            .filter(|sub| {
                let Some(mut candidate) = stem(&sub.name) else {
                    return false;
                };
                // Lowercase each complete candidate, just as for a video stem.
                // In Greek, appending ".en" changes the lowercase form of a final Σ.
                loop {
                    let key = candidate.to_lowercase();
                    if videos.contains(&key) {
                        return key == selected;
                    }
                    if key.len() <= selected.len() {
                        return false;
                    }
                    let Some((prefix, _)) = candidate.rsplit_once(['.', '_', '-', ' ']) else {
                        return false;
                    };
                    candidate = prefix;
                }
            })
            .collect()
    }
}

pub(super) fn normalize_dav_path(raw: &str) -> String {
    let segs = clean_segments(raw);
    if segs.is_empty() {
        "/".into()
    } else {
        format!("/{}", segs.join("/"))
    }
}

pub(super) fn parent_dav_path(normalized: &str) -> Option<String> {
    if normalized == "/" || normalized.is_empty() {
        return None;
    }
    let trimmed = normalized.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => Some("/".into()),
        Some(idx) => Some(trimmed[..idx].to_string()),
    }
}

fn clean_segments(raw_path: &str) -> Vec<&str> {
    let mut stack = Vec::new();
    for part in raw_path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            _ => stack.push(part),
        }
    }
    stack
}

fn decoded_segment(part: &str) -> Option<std::borrow::Cow<'_, str>> {
    let decoded = if part.as_bytes().contains(&b'%') {
        percent_decode_str(part).decode_utf8().ok()?
    } else {
        std::borrow::Cow::Borrowed(part)
    };
    (!matches!(decoded.as_ref(), "." | "..")
        && !decoded.bytes().any(|b| matches!(b, b'/' | b'\\'))
        && validate_single_line(decoded.as_ref(), 4096).is_ok())
    .then_some(decoded)
}

fn href_segments(path: &str) -> Option<Vec<String>> {
    path.split('/')
        .filter(|part| !part.is_empty())
        .map(|part| decoded_segment(part).map(|segment| segment.into_owned()))
        .collect()
}

/// A DAV response can use an absolute path or a URI reference. Paths carry no
/// authority. Resolve every other form (including //host) against the request.
/// Both use the same decoded, exactly-one-child scope check.
fn listing_child(request: &Url, parent: &[String], href: &str) -> Option<(String, bool)> {
    if href.contains('\\') || validate_single_line(href, href.len()).is_err() {
        return None;
    }
    let raw_path = href
        .bytes()
        .position(|b| matches!(b, b'?' | b'#'))
        .map_or(href, |end| &href[..end]);
    let resolved;
    let path = if raw_path.starts_with('/') && !raw_path.starts_with("//") {
        raw_path
    } else {
        // A bare trailing component can denote the directory itself. An
        // explicit ./name/ still identifies a child of the same name.
        if let Some(component) = raw_path.strip_suffix('/')
            && !component.contains('/')
            && parent.last().is_some_and(|last| {
                decoded_segment(component).is_some_and(|name| name.eq_ignore_ascii_case(last))
            })
        {
            return None;
        }
        resolved = request.join(href).ok()?;
        let same_authority = resolved.host_str() == request.host_str()
            && ((resolved.scheme() == request.scheme() && resolved.port() == request.port())
                || (request.scheme() == "https"
                    && resolved.scheme() == "http"
                    && request.port().is_none()
                    && resolved.port().is_none()));
        if !same_authority || has_userinfo(&resolved) {
            return None;
        }
        resolved.path()
    };
    let mut segments = path.split('/').filter(|s| !s.is_empty());
    for expected in parent {
        if !decoded_segment(segments.next()?)?.eq_ignore_ascii_case(expected) {
            return None;
        }
    }
    let name = decoded_segment(segments.next()?)?;
    if segments.next().is_some() || name.starts_with('.') {
        return None;
    }
    Some((name.into_owned(), path.ends_with('/')))
}

pub(super) fn has_userinfo(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

pub(super) fn validate_stream_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw)?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() || has_userinfo(&url) {
        bail!("WebDAV requires an HTTP(S) address without embedded credentials");
    }
    Ok(url)
}
fn sanitize_header_value(value: &str) -> String {
    value.replace(['\r', '\n', '\0'], "")
}

impl WebDavConnection {
    pub(super) fn auth_headers_with_secret(
        &self,
        secret: Option<&str>,
    ) -> BTreeMap<String, String> {
        let mut headers = BTreeMap::new();
        match &self.auth {
            WebDavAuth::None => {}
            WebDavAuth::Basic { username } => {
                let u = username.replace(['\r', '\n', '\0'], "");
                let p = secret.unwrap_or("").replace(['\r', '\n', '\0'], "");
                headers.insert(
                    "Authorization".into(),
                    format!("Basic {}", BASE64_STANDARD.encode(format!("{u}:{p}"))),
                );
            }
            WebDavAuth::Bearer => {
                if let Some(tok) = secret.map(sanitize_header_value).filter(|t| !t.is_empty()) {
                    headers.insert("Authorization".into(), format!("Bearer {tok}"));
                }
            }
        }
        headers
    }

    pub(super) fn root_segments(&self) -> Result<(Url, Vec<String>)> {
        let mut base_url = validate_stream_url(&self.endpoint)?;
        base_url.set_query(None);
        base_url.set_fragment(None);
        let mut segs = href_segments(base_url.path()).context("invalid WebDAV endpoint path")?;
        segs.extend(
            clean_segments(&self.base_path)
                .into_iter()
                .map(str::to_owned),
        );
        Ok((base_url, segs))
    }

    pub(super) fn build_url(&self, rel_path: &str, is_dir: bool) -> Result<Url> {
        let (url, root) = self.root_segments()?;
        Ok(build_url(url, &root, rel_path, is_dir))
    }
}

fn build_url(mut url: Url, root: &[String], rel_path: &str, is_dir: bool) -> Url {
    use std::fmt::Write;
    let mut path = String::new();
    for segment in root
        .iter()
        .map(String::as_str)
        .chain(clean_segments(rel_path))
    {
        path.push('/');
        write!(
            path,
            "{}",
            utf8_percent_encode(segment, PATH_SEGMENT_ENCODE_SET)
        )
        .expect("cannot fail writing to String");
    }
    if path.is_empty() || is_dir {
        path.push('/');
    }
    url.set_path(&path);
    url
}

fn parse_month(m: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    MONTHS
        .iter()
        .position(|k| k.eq_ignore_ascii_case(m))
        .map(|i| i as u32 + 1)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    // Civil-day conversion alone would roll an impossible date into the next month.
    let last_day = match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    };
    if !(1..=last_day).contains(&day) || !(1970..=9999).contains(&year) {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    Some(era * 146_097 + (yoe * 365 + yoe / 4 - yoe / 100 + doy) - 719_468)
}

/// Parses an HTTP-date (`<d:getlastmodified>`, RFC 1123 / RFC 850 / asctime) into Unix seconds.
pub(super) fn parse_http_date(raw: &str) -> Option<u64> {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    let (year, month, day, hms) = match parts.as_slice() {
        [_, d, mon, y, t, tz] if matches!(*tz, "GMT" | "UTC" | "+0000" | "-0000") => {
            (y.parse().ok()?, parse_month(mon)?, d.parse().ok()?, *t)
        }
        [_, dmy, t, tz] if matches!(*tz, "GMT" | "UTC") => {
            let (d, rest) = dmy.split_once('-')?;
            let (mon, yy) = rest.split_once('-')?;
            if yy.len() != 2 || !yy.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let yy: i64 = yy.parse().ok()?;
            let y = if yy < 70 { 2000 + yy } else { 1900 + yy };
            (y, parse_month(mon)?, d.parse().ok()?, *t)
        }
        [_, mon, d, t, y] => (y.parse().ok()?, parse_month(mon)?, d.parse().ok()?, *t),
        _ => return None,
    };
    let days = days_from_civil(year, month, day).filter(|&d| d >= 0)? as u64;
    let mut it = hms.split(':');
    let (h, m, s): (u64, u64, u64) = (
        it.next()?.parse().ok()?,
        it.next()?.parse().ok()?,
        it.next()?.parse().ok()?,
    );
    (it.next().is_none() && h < 24 && m < 60 && s <= 60)
        .then(|| days * 86_400 + h * 3_600 + m * 60 + s.min(59))
}

fn is_tag(node: roxmltree::Node<'_, '_>, local: &str) -> bool {
    node.is_element()
        && node.tag_name().namespace() == Some("DAV:")
        && node.tag_name().name() == local
}

fn child_by_tag<'a, 'i>(
    node: roxmltree::Node<'a, 'i>,
    local: &str,
) -> Option<roxmltree::Node<'a, 'i>> {
    node.children().find(|c| is_tag(*c, local))
}

fn status_is_ok(status_text: &str) -> bool {
    status_text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .is_some_and(|c| (200..300).contains(&c))
}

/// A read completion is one bounded guest call. Consume complete direct
/// children on each read; never expose a page until the actual XML ends.
pub(super) const PROPFIND_READ_BYTES: u32 = 64 * 1024;
const MAX_XML_NODES: u32 = 524_288;
const MAX_ITEMS: usize = 10_000;
const MAX_CHILD_NAME_BYTES: usize = 1024;

pub(super) struct Propfind {
    input: Vec<u8>,
    received: usize,
    scan_at: usize,
    consumed_nodes: u32,
    parent: Vec<String>,
    seen: HashSet<String>,
    listing: WebDavListResult,
}

// Only locate complete XML element boundaries. roxmltree remains responsible
// for validating each batch, including matching names, namespaces and entities.
// Retain the original prolog and root opening in the input for the next batch.
fn complete_children(xml: &str) -> Option<(usize, usize, String)> {
    use xmlparser::{ElementEnd, Token, Tokenizer};
    let mut depth = 0;
    let (mut name, mut start, mut end) = ("", 0, 0);
    for token in Tokenizer::from(xml) {
        match token {
            Ok(Token::ElementStart { span, .. }) if depth == 0 => {
                name = &span.as_str()[1..];
            }
            Ok(Token::ElementEnd { end: tag, span }) => match tag {
                ElementEnd::Open => {
                    depth += 1;
                    if depth == 1 {
                        start = span.end();
                    }
                }
                ElementEnd::Empty if depth == 0 => return None,
                ElementEnd::Close(..) if depth <= 1 => break,
                ElementEnd::Empty | ElementEnd::Close(..) => {
                    if matches!(tag, ElementEnd::Close(..)) {
                        depth -= 1;
                    }
                    if depth == 1 {
                        end = span.end();
                    }
                }
            },
            // Incomplete tokens stay in the input. On EOF the strict parser
            // sees the entire remaining suffix, including the real closing tag.
            Err(_) => break,
            _ => {}
        }
    }
    (end > start).then(|| (start, end, format!("</{name}>")))
}

impl Propfind {
    pub(super) fn new(url: &Url, path: &str) -> Result<Self, ErrorCode> {
        let path = normalize_dav_path(path);
        Ok(Self {
            input: Vec::new(),
            received: 0,
            scan_at: PROPFIND_READ_BYTES as usize / 2,
            consumed_nodes: 0,
            parent: href_segments(url.path()).ok_or(ErrorCode::InvalidArgument)?,
            seen: HashSet::new(),
            listing: WebDavListResult {
                parent_path: parent_dav_path(&path),
                path,
                ..Default::default()
            },
        })
    }

    pub(super) fn push(
        &mut self,
        request_url: &Url,
        bytes: &[u8],
        eof: bool,
    ) -> Result<Option<WebDavListResult>, ErrorCode> {
        if bytes.len() > MAX_PROPFIND_XML_BYTES - self.received {
            return Err(ErrorCode::QuotaExceeded);
        }
        self.received += bytes.len();
        self.input.extend_from_slice(bytes);
        if eof {
            let data = std::mem::take(&mut self.input);
            let xml = std::str::from_utf8(&data).map_err(|_| ErrorCode::InvalidArgument)?;
            self.consume(request_url, xml, true)?;
            let mut listing = std::mem::take(&mut self.listing);
            listing
                .subfolders
                .sort_by(|a, b| library::natural_cmp(&a.name, &b.name));
            listing
                .entries
                .sort_by(|a, b| library::natural_cmp(&a.name, &b.name));
            listing
                .subtitles
                .sort_by(|a, b| library::natural_cmp(&a.name, &b.name));
            return Ok(Some(listing));
        }
        if bytes.is_empty() {
            return Err(ErrorCode::IoError);
        }
        if self.input.len() < self.scan_at {
            return Ok(None);
        }
        let xml = match std::str::from_utf8(&self.input) {
            Ok(xml) => xml,
            Err(e) if e.error_len().is_none() => {
                std::str::from_utf8(&self.input[..e.valid_up_to()])
                    .map_err(|_| ErrorCode::InvalidArgument)?
            }
            Err(_) => return Err(ErrorCode::InvalidArgument),
        };
        if let Some((start, end, close)) = complete_children(xml) {
            let mut batch = String::with_capacity(end + close.len());
            batch.push_str(&xml[..end]);
            batch.push_str(&close);
            self.input.drain(start..end);
            self.consume(request_url, &batch, false)?;
        }
        // Avoid repeatedly scanning a large incomplete element on short reads.
        self.scan_at = self.input.len() + self.input.len().max(PROPFIND_READ_BYTES as usize / 2);
        Ok(None)
    }

    fn consume(&mut self, request_url: &Url, xml: &str, eof: bool) -> Result<(), ErrorCode> {
        let WebDavListResult {
            path: normalized_dir,
            subfolders,
            entries,
            subtitles,
            ..
        } = &mut self.listing;
        let seen = &mut self.seen;
        if self.consumed_nodes >= MAX_XML_NODES {
            return Err(ErrorCode::QuotaExceeded);
        }
        let doc = roxmltree::Document::parse_with_options(
            xml,
            roxmltree::ParsingOptions {
                allow_dtd: false,
                nodes_limit: MAX_XML_NODES.saturating_sub(self.consumed_nodes),
            },
        )
        .map_err(|err| match err {
            roxmltree::Error::NodesLimitReached => ErrorCode::QuotaExceeded,
            _ => ErrorCode::InvalidArgument,
        })?;

        let root = doc.root_element();
        if !is_tag(root, "multistatus") {
            return Err(ErrorCode::InvalidArgument);
        }

        // The prolog, root and trailing nodes are accounted for by the final parse.
        if !eof {
            self.consumed_nodes += (root.descendants().len() - 1) as u32;
        }
        let responses = root.children().filter(|n| is_tag(*n, "response"));
        seen.reserve(responses.clone().take(MAX_ITEMS - seen.len()).count());
        for resp_node in responses {
            if child_by_tag(resp_node, "status")
                .and_then(|status| status.text())
                .is_some_and(|status| !status_is_ok(status))
            {
                continue;
            }
            let Some(href_raw) = child_by_tag(resp_node, "href")
                .and_then(|n| n.text())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };

            let mut statuses = resp_node
                .children()
                .filter(|n| is_tag(*n, "propstat"))
                .peekable();
            let has_statuses = statuses.peek().is_some();
            let direct = (!has_statuses)
                .then(|| child_by_tag(resp_node, "prop"))
                .flatten();
            let mut ok_props = direct
                .into_iter()
                .chain(statuses.filter_map(|status| {
                    if child_by_tag(status, "status")
                        .and_then(|s| s.text())
                        .is_some_and(|s| !status_is_ok(s))
                    {
                        return None;
                    }
                    child_by_tag(status, "prop")
                }))
                .peekable();
            if has_statuses && ok_props.peek().is_none() {
                continue;
            }

            let (mut is_collection, mut content_length, mut modified_secs, mut display_name) =
                (false, 0u64, 0u64, None);
            for prop in ok_props {
                if child_by_tag(prop, "resourcetype")
                    .is_some_and(|rt| rt.descendants().any(|d| is_tag(d, "collection")))
                {
                    is_collection = true;
                }
                if let Some(t) = child_by_tag(prop, "getcontentlength").and_then(|n| n.text())
                    && let Ok(parsed) = t.trim().parse::<u64>()
                {
                    content_length = parsed;
                }
                if let Some(t) = child_by_tag(prop, "getlastmodified").and_then(|n| n.text())
                    && let Some(ts) = parse_http_date(t)
                {
                    modified_secs = ts;
                }
                if let Some(dn) = child_by_tag(prop, "displayname")
                    .and_then(|n| n.text())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    display_name = Some(dn.to_string());
                }
            }

            let Some((child_name, directory_href)) =
                listing_child(request_url, &self.parent, href_raw)
            else {
                continue;
            };
            is_collection |= directory_href;
            let classify = |name: String| {
                let path = Path::new(&name);
                let kind = library::kind_of(path);
                (kind.is_some() || library::is_subtitle(path)).then_some((name, kind))
            };
            let clean_display_name = |raw: String| -> Option<String> {
                let cleaned: String = raw
                    .chars()
                    .filter(|&ch| {
                        !matches!(ch, '/' | '\\')
                            && !ch.is_control()
                            && !iris_plugin_sdk::api::is_bidi_control(ch)
                    })
                    .collect();
                let trimmed = cleaned.trim();
                (!trimmed.is_empty() && trimmed.len() <= MAX_CHILD_NAME_BYTES)
                    .then(|| trimmed.to_owned())
            };
            // Filter unsupported non-media files before checking path/name limits or
            // directory item capacity so unrelated sidecars with long names never fail
            // the whole directory (#317).
            let classified = if is_collection {
                None
            } else {
                let Some(found) = classify(child_name.clone())
                    .or_else(|| classify(clean_display_name(display_name?)?))
                else {
                    continue;
                };
                Some(found)
            };

            let mut item_rel = String::with_capacity(normalized_dir.len() + 1 + child_name.len());
            item_rel.push_str(normalized_dir);
            if normalized_dir != "/" {
                item_rel.push('/');
            }
            item_rel.push_str(&child_name);
            if item_rel.len() > 4096 || child_name.len() > MAX_CHILD_NAME_BYTES {
                return Err(ErrorCode::InvalidArgument);
            }
            if seen.len() >= MAX_ITEMS && !seen.contains(&item_rel) {
                return Err(ErrorCode::QuotaExceeded);
            }
            if is_collection {
                if seen.insert(item_rel.clone()) {
                    subfolders.push(WebDavFolder {
                        path: item_rel,
                        name: child_name,
                        modified_secs,
                    });
                }
                continue;
            }

            let (classify_name, kind) = classified.expect("non-collection already classified");
            if let Some(kind) = kind {
                if seen.insert(item_rel.clone()) {
                    entries.push(WebDavEntry {
                        path: item_rel,
                        name: classify_name,
                        kind,
                        size: content_length,
                        modified_secs,
                    });
                }
            } else if seen.insert(item_rel.clone()) {
                subtitles.push(WebDavSubtitle {
                    path: item_rel,
                    name: classify_name,
                });
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod batches {
    use super::*;

    #[test]
    fn natural_order_applies_to_decoded_children_and_display_names_without_changing_paths() {
        use std::fmt::Write as _;
        let url = Url::parse("https://nas.example/dav/").unwrap();
        let expected = [
            ("EP1", "mp4", Kind::Video),
            ("ep001", "mp4", Kind::Video),
            ("İ2", "JPG", Kind::Photo),
            ("i\u{307}10", "JPG", Kind::Photo),
            ("K2", "mp3", Kind::Audio),
            ("k10", "mp3", Kind::Audio),
            ("Σ2", "mp4", Kind::Video),
            ("ς10", "mp4", Kind::Video),
        ];
        let mut xml = String::from("<multistatus xmlns='DAV:'>");
        for (i, (stem, ext, _)) in expected.iter().enumerate().rev() {
            let encoded = utf8_percent_encode(stem, PATH_SEGMENT_ENCODE_SET);
            write!(
                xml,
                "<response><href>/dav/{encoded}/</href></response>\
                 <response><href>/dav/{encoded}.srt</href></response>\
                 <response><href>/dav/id{i}</href><prop>\
                 <displayname>{stem}.{ext}</displayname></prop></response>"
            )
            .unwrap();
        }
        xml.push_str("</multistatus>");
        let listing = Propfind::new(&url, "/")
            .unwrap()
            .push(&url, xml.as_bytes(), true)
            .unwrap()
            .unwrap();
        assert_eq!(listing.subfolders.len(), expected.len());
        assert_eq!(listing.entries.len(), expected.len());
        assert_eq!(listing.subtitles.len(), expected.len());
        for (i, (stem, ext, kind)) in expected.into_iter().enumerate() {
            assert_eq!(listing.subfolders[i].name, stem);
            assert_eq!(listing.subtitles[i].name, format!("{stem}.srt"));
            let entry = &listing.entries[i];
            assert_eq!(entry.name, format!("{stem}.{ext}"));
            assert_eq!(entry.path, format!("/id{i}"));
            assert_eq!(entry.kind, kind);
        }
    }

    #[test]
    fn every_split_retains_xml_context_and_commits_only_at_eof() {
        let url = Url::parse("https://nas.example/dav/").unwrap();
        let xml = concat!(
            "<?xml version='1.0'?><d:multistatus xmlns:d='DAV:' xmlns:x='urn:not-dav'>",
            "<d:response><d:href>/dav/ep10.mp4</d:href></d:response>",
            "<!-- </d:response> --><x:response><d:href>/dav/ignored.mp4</d:href></x:response>",
            "<d:response><d:href>/dav/ep2.mp4</d:href><d:prop>",
            "<d:displayname><![CDATA[中文</d:response>]]></d:displayname></d:prop></d:response>",
            "<d:response><d:href>/dav/ep10.mp4</d:href></d:response>",
            "<d:response><d:href>/dav/影片&amp;1.mp4</d:href></d:response></d:multistatus>"
        );
        let expected = Propfind::new(&url, "/")
            .unwrap()
            .push(&url, xml.as_bytes(), true)
            .unwrap()
            .unwrap();
        assert_eq!(
            expected
                .entries
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>(),
            ["/ep2.mp4", "/ep10.mp4", "/影片&1.mp4"]
        );
        for cut in 1..=xml.len() {
            let mut parser = Propfind::new(&url, "/").unwrap();
            parser.scan_at = 1;
            let (first, last) = xml.as_bytes().split_at(cut);
            assert_eq!(parser.push(&url, first, false), Ok(None), "cut {cut}");
            assert_eq!(
                parser.push(&url, last, true).unwrap().as_ref(),
                Some(&expected),
                "cut {cut}"
            );
        }
    }

    #[test]
    fn invalid_final_document_can_never_publish_a_valid_prefix() {
        let url = Url::parse("https://nas.example/dav/").unwrap();
        for suffix in [
            "",
            "</wrong>",
            "</multistatus><extra/>",
            "<!DOCTYPE x></multistatus>",
            "<bad></multistatus>",
        ] {
            let mut parser = Propfind::new(&url, "/").unwrap();
            let prefix = format!(
                "<multistatus xmlns='DAV:'>{}<response><href>/dav/a.mp4</href></response>",
                " ".repeat(32 * 1024)
            );
            assert_eq!(parser.push(&url, prefix.as_bytes(), false), Ok(None));
            assert_eq!(parser.listing.entries.len(), 1);
            assert!(parser.input.len() < 64);
            assert_eq!(
                parser.push(&url, suffix.as_bytes(), true),
                Err(ErrorCode::InvalidArgument)
            );
        }
    }

    #[test]
    fn quotas_apply_to_the_whole_response_across_reads() {
        let url = Url::parse("https://nas.example/dav/").unwrap();
        let mut parser = Propfind::new(&url, "/").unwrap();
        let xml = format!("<multistatus xmlns='DAV:'>{}", "<x/>".repeat(10_000));
        assert_eq!(parser.push(&url, xml.as_bytes(), false), Ok(None));
        assert_eq!(parser.consumed_nodes, 10_000);
        assert_eq!(parser.received, xml.len());
        let tail = format!("{}</multistatus>", "<x/>".repeat(515_000));
        assert_eq!(
            parser.push(&url, tail.as_bytes(), true),
            Err(ErrorCode::QuotaExceeded)
        );

        let mut parser = Propfind::new(&url, "/").unwrap();
        parser.received = MAX_PROPFIND_XML_BYTES - 1;
        assert_eq!(
            parser.push(&url, b"xx", false),
            Err(ErrorCode::QuotaExceeded)
        );

        let mut parser = Propfind::new(&url, "/").unwrap();
        assert_eq!(
            parser.push(&url, b"<multistatus xmlns='DAV:'>", false),
            Ok(None)
        );
        for batch in 0..10 {
            use std::fmt::Write as _;
            let mut rows = String::new();
            for i in 0..1000 {
                write!(
                    rows,
                    "<response><href>/dav/{batch}-{i}.mp4</href></response>"
                )
                .unwrap();
            }
            assert_eq!(parser.push(&url, rows.as_bytes(), false), Ok(None));
            assert_eq!(parser.seen.len(), (batch + 1) * 1000);
        }
        assert_eq!(
            parser.push(
                &url,
                b"<response><href>/dav/more.mp4</href></response></multistatus>",
                true
            ),
            Err(ErrorCode::QuotaExceeded)
        );
    }

    #[test]
    fn long_cjk_filenames_and_oversized_ignored_files_do_not_break_directory_listing() {
        let url = Url::parse("https://nas.example/dav/").unwrap();
        let long_cjk_stem = "中文长文件名测试合集".repeat(12); // 120 chars = 360 UTF-8 bytes (> 256B, <= 1024B)
        let long_video = format!("{long_cjk_stem}.mp4");
        let long_sub = format!("{long_cjk_stem}.zh.srt");
        let long_dir = format!("{long_cjk_stem}_目录");
        let oversized_ignored = format!("{}.nfo", "x".repeat(1200)); // > 1024B but unsupported extension
        let enc = |s: &str| utf8_percent_encode(s, PATH_SEGMENT_ENCODE_SET).to_string();
        let xml = format!(
            concat!(
                "<d:multistatus xmlns:d='DAV:'>",
                "<d:response><d:href>/dav/{}/</d:href><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:response>",
                "<d:response><d:href>/dav/{}</d:href><d:prop><d:getcontentlength>1024</d:getcontentlength></d:prop></d:response>",
                "<d:response><d:href>/dav/{}</d:href><d:prop/></d:response>",
                "<d:response><d:href>/dav/{}</d:href><d:prop/></d:response>",
                "</d:multistatus>"
            ),
            enc(&long_dir),
            enc(&long_video),
            enc(&long_sub),
            enc(&oversized_ignored),
        );
        let listing = Propfind::new(&url, "/")
            .unwrap()
            .push(&url, xml.as_bytes(), true)
            .unwrap()
            .unwrap();
        assert_eq!(listing.subfolders.len(), 1);
        assert_eq!(listing.subfolders[0].name, long_dir);
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].name, long_video);
        assert_eq!(listing.subtitles.len(), 1);
        assert_eq!(listing.subtitles[0].name, long_sub);
        assert_eq!(listing.matching_subtitles(&long_video).len(), 1);
    }
}
