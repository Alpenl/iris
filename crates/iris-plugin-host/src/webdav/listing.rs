//! Only direct DAV children of the authorized directory become selectable.
//! Check the original spelling *before* a URL parser can collapse dot segments.
use super::{Entry, Error, Folder, MAX_XML_BYTES, Target};
use iris_base::{
    net::{
        http_client::{contains_forbidden_url_char, validate_stream_url},
        range::parse_decimal_u64,
    },
    text::has_control_or_bidi,
};
use percent_encoding::percent_decode_str;
use roxmltree::{Document, Node, ParsingOptions};
use std::collections::HashSet;
use url::Url;

pub(super) const MAX_ITEMS: usize = 10_000;
const MAX_NAME: usize = 1024;
const MAX_STORED: usize = 8 << 20;

fn clean(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && !has_control_or_bidi(value)
        && !value.contains(['\u{2028}', '\u{2029}', '\\'])
}

pub(super) fn segment(raw: &str) -> Option<String> {
    let name = percent_decode_str(raw).decode_utf8().ok()?;
    // A second percent decode must not turn a listed name into a different
    // path, even when the upstream service and a proxy decode separately.
    if matches!(name.as_ref(), "." | "..")
        || !clean(&name)
        || name.contains('/')
        || name
            .as_bytes()
            .windows(3)
            .any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit())
    {
        return None;
    }
    Some(name.into_owned())
}

fn valid_reference(raw: &str) -> bool {
    raw.len() <= 4096
        && clean(raw)
        && !raw.contains(['?', '#'])
        && !contains_forbidden_url_char(raw)
}

fn absolute(raw: &str) -> Option<Url> {
    if !valid_reference(raw) {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.is_empty() || authority.contains(['@', '%']) || path.starts_with('/') {
        return None;
    }
    if !path.is_empty() {
        for part in path.strip_suffix('/').unwrap_or(path).split('/') {
            segment(part)?;
        }
    }
    let url = validate_stream_url(raw).ok()?;
    (url.username().is_empty() && url.password().is_none()).then_some(url)
}

pub(super) fn collection_url(raw: &str) -> Option<Url> {
    let mut url = absolute(raw)?;
    if !url.path().ends_with('/') {
        url.path_segments_mut().ok()?.push("");
    }
    if url.as_str().len() > 4096
        || url
            .path_segments()?
            .any(|part| percent_decode_str(part).count() > MAX_NAME)
    {
        return None;
    }
    Some(url)
}

fn child(parent: &Url, raw: &str) -> Option<(String, Url, bool)> {
    if !valid_reference(raw) || raw.starts_with("//") {
        return None;
    }
    let resolved;
    let suffix = if raw.starts_with('/') {
        raw.strip_prefix(parent.path())?
    } else if raw.contains("://") {
        resolved = absolute(raw)?;
        if resolved.origin() != parent.origin() {
            return None;
        }
        resolved.path().strip_prefix(parent.path())?
    } else if raw.contains(':') {
        // RFC 3986 §4.2: a relative-path reference's first segment cannot contain
        // an unencoded colon (`javascript:...`, `file:...`, `https:evil/...`).
        return None;
    } else {
        raw
    };
    let leaf = suffix.strip_suffix('/').unwrap_or(suffix);
    let name = segment(leaf)?;
    let mut url = parent.clone();
    url.set_path(&format!("{}{leaf}", parent.path()));
    Some((name, url, suffix.ends_with('/')))
}

fn tag(n: Node<'_, '_>, name: &str) -> bool {
    n.is_element() && n.tag_name().namespace() == Some("DAV:") && n.tag_name().name() == name
}

fn unique<'a, 'i>(parents: &[Node<'a, 'i>], name: &str) -> Result<Option<Node<'a, 'i>>, Error> {
    let mut nodes = parents
        .iter()
        .flat_map(|parent| parent.children())
        .filter(|node| tag(*node, name));
    let first = nodes.next();
    if nodes.next().is_some() {
        Err(Error::Response)
    } else {
        Ok(first)
    }
}

fn scalar<'a>(parents: &[Node<'a, '_>], name: &str) -> Result<Option<&'a str>, Error> {
    let Some(node) = unique(parents, name)? else {
        return Ok(None);
    };
    if node.children().count() > 1 || node.children().any(|c| !c.is_text()) {
        return Err(Error::Response);
    }
    Ok(node.text())
}

fn ok(status: &str) -> bool {
    let mut words = status.split_ascii_whitespace();
    matches!(words.next(), Some("HTTP/1.0" | "HTTP/1.1" | "HTTP/2")) && words.next() == Some("200")
}

pub(super) fn parse_response(
    folder: &Folder,
    body: &[u8],
    display_names: bool,
) -> Result<Vec<Entry>, Error> {
    if body.len() > MAX_XML_BYTES {
        return Err(Error::Limit);
    }
    let xml = std::str::from_utf8(body).map_err(|_| Error::Response)?;
    let document = Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 524_288,
        },
    )
    .map_err(|e| match e {
        roxmltree::Error::NodesLimitReached => Error::Limit,
        _ => Error::Response,
    })?;
    let root = document.root_element();
    if !tag(root, "multistatus") {
        return Err(Error::Response);
    }
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let mut stored = 0;
    let mut props = Vec::new();
    for row in root.children().filter(|node| tag(*node, "response")) {
        let Some(href) = scalar(&[row], "href")? else {
            continue;
        };
        if href.len() > 4096 {
            return Err(Error::Limit);
        }
        let Some((name, mut url, dir)) = child(&folder.url, href) else {
            continue;
        };
        if name.len() > MAX_NAME || url.as_str().len() > 4096 || seen.len() >= MAX_ITEMS {
            return Err(Error::Limit);
        }
        // A denial and a success for the same name are also ambiguous.
        if !seen.insert(name.clone()) {
            return Err(Error::Response);
        }
        if scalar(&[row], "status")?.is_some_and(|s| !ok(s)) {
            continue;
        }
        // Servers may split successful properties across groups. Never
        // accept duplicate values or import a field from a failed group.
        props.clear();
        for group in row.children().filter(|node| tag(*node, "propstat")) {
            if !scalar(&[group], "status")?.is_some_and(ok) {
                continue;
            }
            props.push(unique(&[group], "prop")?.ok_or(Error::Response)?);
        }
        if props.is_empty() {
            continue;
        }
        let collection = unique(&props, "resourcetype")?
            .is_some_and(|ty| ty.children().any(|c| tag(c, "collection")));
        let display = scalar(&props, "displayname")?.filter(|s| {
            display_names && *s != name && s.len() <= MAX_NAME && clean(s) && !s.contains('/')
        });
        // A long display name must not hide the selected object's real name.
        let label = display.map_or_else(|| name.clone(), |s| format!("{name} · {s}"));
        let tag = scalar(&props, "getetag")?.filter(|s| s.len() <= MAX_NAME && clean(s));
        stored += label.len() + url.as_str().len() + tag.map_or(0, str::len) + size_of::<Entry>();
        if stored > MAX_STORED {
            return Err(Error::Limit);
        }
        let target = if collection {
            if url.as_str().len() == 4096 {
                return Err(Error::Limit);
            }
            url.path_segments_mut()
                .map_err(|_| Error::Address)?
                .push("");
            Target::Folder(Folder {
                root: folder.root.clone(),
                url,
            })
        } else if dir {
            // Never infer directory access from a trailing slash alone.
            continue;
        } else {
            let size = scalar(&props, "getcontentlength")?.and_then(|s| parse_decimal_u64(s).ok());
            Target::File {
                url,
                size,
                etag: tag.map(str::to_owned),
            }
        };
        entries.push(Entry {
            name: label,
            target,
        });
    }
    Ok(entries)
}
