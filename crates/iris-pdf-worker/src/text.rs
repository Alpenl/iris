//! Bounded in-worker PDF text extractor for platforms whose system PDF renderer
//! only rasterizes pages (Windows `Windows.Data.Pdf`). Parses uncompressed
//! page content streams (`BT ... Tj / TJ ... ET`) and optional `ToUnicode`
//! `beginbfchar` maps strictly within bounded CPU and memory budgets. Returns
//! an empty buffer (mapped to `PageText::Unavailable`) on compressed or complex
//! streams rather than guessing or allocating unboundedly.
#![cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]

use crate::protocol::MAX_CHUNK;
use std::collections::HashMap;

const MAX_OBJECTS_SCANNED: usize = 32_768;
const MAX_STREAM_SCAN_BYTES: usize = 512 * 1024;
const MAX_TEXT_OPS: usize = 16_384;

#[derive(Clone, Copy)]
struct ObjSpan {
    start: usize,
    end: usize,
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from + needle.len() > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| from + i)
}

fn parse_objects(pdf: &[u8]) -> HashMap<u32, ObjSpan> {
    let mut objects = HashMap::new();
    let mut pos = 0;
    while pos < pdf.len() && objects.len() < MAX_OBJECTS_SCANNED {
        let Some(obj_kw) = find_bytes(pdf, b" obj", pos) else {
            break;
        };
        let after_kw = obj_kw + 4;
        if after_kw >= pdf.len()
            || !matches!(pdf[after_kw], b'\n' | b'\r' | b' ' | b'\t' | b'<' | b'[')
        {
            pos = after_kw;
            continue;
        }
        // Walk back over "<num> <gen>" right before " obj".
        let line_start = pdf[..obj_kw]
            .iter()
            .rposition(|&b| b == b'\n' || b == b'\r')
            .map_or(0, |i| i + 1);
        let header = std::str::from_utf8(&pdf[line_start..obj_kw])
            .ok()
            .map(str::trim);
        let obj_num = header.and_then(|s| {
            let mut parts = s.split_ascii_whitespace();
            let num: u32 = parts.next()?.parse().ok()?;
            let _gen: u32 = parts.next()?.parse().ok()?;
            parts.next().is_none().then_some(num)
        });
        let Some(end_kw) = find_bytes(pdf, b"endobj", after_kw) else {
            break;
        };
        if let Some(num) = obj_num {
            objects.insert(
                num,
                ObjSpan {
                    start: after_kw,
                    end: end_kw,
                },
            );
        }
        pos = end_kw + 6;
    }
    objects
}

fn stream_bytes(body: &[u8]) -> Option<&[u8]> {
    // Skip compressed streams (FlateDecode, etc.) cleanly -> fallback Unavailable.
    if find_bytes(body, b"/Filter", 0).is_some() {
        return None;
    }
    let s_pos = find_bytes(body, b"stream", 0)?;
    let mut start = s_pos + 6;
    if body.get(start..start + 2) == Some(b"\r\n") {
        start += 2;
    } else if body.get(start) == Some(&b'\n') {
        start += 1;
    }
    let end = find_bytes(body, b"endstream", start)?;
    if end.saturating_sub(start) > MAX_STREAM_SCAN_BYTES {
        return None;
    }
    Some(&body[start..end])
}

fn parse_ref_after(slice: &[u8], key: &[u8]) -> Option<u32> {
    let idx = find_bytes(slice, key, 0)? + key.len();
    let tail = &slice[idx..];
    let text = std::str::from_utf8(tail).ok()?;
    let mut parts = text.split_ascii_whitespace();
    let num: u32 = parts.next()?.parse().ok()?;
    let _gen: u32 = parts.next()?.parse().ok()?;
    let r = parts.next()?;
    (r == "R" || r.starts_with('R')).then_some(num)
}

fn parse_kids_refs(pages_dict: &[u8]) -> Vec<u32> {
    let Some(kids) = find_bytes(pages_dict, b"/Kids", 0) else {
        return Vec::new();
    };
    let Some(open) = find_bytes(pages_dict, b"[", kids) else {
        return Vec::new();
    };
    let Some(close) = find_bytes(pages_dict, b"]", open) else {
        return Vec::new();
    };
    let Ok(text) = std::str::from_utf8(&pages_dict[open + 1..close]) else {
        return Vec::new();
    };
    let tokens: Vec<&str> = text.split_ascii_whitespace().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 < tokens.len() && out.len() < crate::protocol::MAX_PAGES as usize {
        if tokens[i + 2] == "R"
            && let (Ok(num), Ok(_gen)) = (tokens[i].parse::<u32>(), tokens[i + 1].parse::<u32>())
        {
            out.push(num);
            i += 3;
            continue;
        }
        i += 1;
    }
    out
}

fn collect_pages(
    pdf: &[u8],
    objects: &HashMap<u32, ObjSpan>,
    node_id: u32,
    depth: usize,
    pages: &mut Vec<u32>,
) {
    if depth > 16 || pages.len() >= crate::protocol::MAX_PAGES as usize {
        return;
    }
    let Some(&span) = objects.get(&node_id) else {
        return;
    };
    let body = &pdf[span.start..span.end];
    if find_bytes(body, b"/Type /Pages", 0).is_some()
        || find_bytes(body, b"/Type/Pages", 0).is_some()
    {
        for kid in parse_kids_refs(body) {
            collect_pages(pdf, objects, kid, depth + 1, pages);
        }
    } else if find_bytes(body, b"/Type /Page", 0).is_some()
        || find_bytes(body, b"/Type/Page", 0).is_some()
    {
        pages.push(node_id);
    }
}

fn parse_to_unicode(pdf: &[u8], objects: &HashMap<u32, ObjSpan>) -> HashMap<u8, char> {
    let mut cmap = HashMap::new();
    for &span in objects.values() {
        let body = &pdf[span.start..span.end];
        let Some(stream) = stream_bytes(body) else {
            continue;
        };
        if find_bytes(stream, b"beginbfchar", 0).is_none() {
            continue;
        }
        let Ok(text) = std::str::from_utf8(stream) else {
            continue;
        };
        let mut inside = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.ends_with("beginbfchar") {
                inside = true;
                continue;
            }
            if trimmed == "endbfchar" {
                inside = false;
                continue;
            }
            if !inside {
                continue;
            }
            let mut parts = trimmed.split_ascii_whitespace();
            let (Some(src), Some(dst)) = (parts.next(), parts.next()) else {
                continue;
            };
            let src_hex = src.trim_start_matches('<').trim_end_matches('>');
            let dst_hex = dst.trim_start_matches('<').trim_end_matches('>');
            if src_hex.len() == 2
                && dst_hex.len() == 4
                && let (Ok(code), Ok(cp)) = (
                    u8::from_str_radix(src_hex, 16),
                    u32::from_str_radix(dst_hex, 16),
                )
                && let Some(ch) = char::from_u32(cp)
            {
                cmap.insert(code, ch);
            }
        }
    }
    cmap
}

fn decode_bytes(raw: &[u8], cmap: &HashMap<u8, char>, out: &mut String) {
    for &b in raw {
        if out.len() >= MAX_CHUNK {
            break;
        }
        if let Some(&ch) = cmap.get(&b) {
            out.push(ch);
        } else if matches!(b, 0x20..=0x7e | b'\n' | b'\r' | b'\t') {
            out.push(char::from(b));
        }
    }
}

fn parse_literal_string(data: &[u8], start: usize) -> Option<(Vec<u8>, usize)> {
    if data.get(start) != Some(&b'(') {
        return None;
    }
    let mut out = Vec::new();
    let mut i = start + 1;
    let mut depth = 1usize;
    while i < data.len() && out.len() < MAX_CHUNK {
        match data[i] {
            b'\\' => {
                i += 1;
                if i >= data.len() {
                    break;
                }
                match data[i] {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0c),
                    b'(' | b')' | b'\\' => out.push(data[i]),
                    b'0'..=b'7' => {
                        let mut val = data[i] - b'0';
                        for _ in 0..2 {
                            if i + 1 < data.len() && matches!(data[i + 1], b'0'..=b'7') {
                                i += 1;
                                val = val.wrapping_mul(8).wrapping_add(data[i] - b'0');
                            } else {
                                break;
                            }
                        }
                        out.push(val);
                    }
                    _ => out.push(data[i]),
                }
            }
            b'(' => {
                depth += 1;
                out.push(b'(');
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((out, i + 1));
                }
                out.push(b')');
            }
            b => out.push(b),
        }
        i += 1;
    }
    None
}

fn parse_hex_string(data: &[u8], start: usize) -> Option<(Vec<u8>, usize)> {
    if data.get(start) != Some(&b'<') || data.get(start + 1) == Some(&b'<') {
        return None;
    }
    let end = data[start + 1..].iter().position(|&b| b == b'>')? + start + 1;
    let mut hex = Vec::new();
    for &b in &data[start + 1..end] {
        if b.is_ascii_hexdigit() {
            hex.push(b);
        }
    }
    if hex.len() % 2 == 1 {
        hex.push(b'0');
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_chunks::<2>().0 {
        let Ok(s) = std::str::from_utf8(pair) else {
            return None;
        };
        if let Ok(byte) = u8::from_str_radix(s, 16) {
            out.push(byte);
        }
    }
    Some((out, end + 1))
}

fn extract_from_content_stream(stream: &[u8], cmap: &HashMap<u8, char>) -> String {
    let mut out = String::new();
    let mut pos = 0;
    let mut ops = 0usize;
    while pos < stream.len() && ops < MAX_TEXT_OPS && out.len() < MAX_CHUNK {
        let Some(bt) = find_bytes(stream, b"BT", pos) else {
            break;
        };
        let Some(et) = find_bytes(stream, b"ET", bt + 2) else {
            break;
        };
        let block = &stream[bt + 2..et];
        let mut i = 0;
        let mut pending: Vec<Vec<u8>> = Vec::new();
        while i < block.len() && ops < MAX_TEXT_OPS && out.len() < MAX_CHUNK {
            match block[i] {
                b'(' => {
                    if let Some((bytes, next)) = parse_literal_string(block, i) {
                        pending.push(bytes);
                        i = next;
                        continue;
                    }
                }
                b'<' if block.get(i + 1) != Some(&b'<') => {
                    if let Some((bytes, next)) = parse_hex_string(block, i) {
                        pending.push(bytes);
                        i = next;
                        continue;
                    }
                }
                b'T' if matches!(block.get(i + 1), Some(b'j' | b'J'))
                    && block
                        .get(i + 2)
                        .is_none_or(|b| b.is_ascii_whitespace() || *b == b'%' || *b == b'/') =>
                {
                    ops += 1;
                    if !out.is_empty() && !out.ends_with([' ', '\n']) {
                        out.push('\n');
                    }
                    for segment in pending.drain(..) {
                        decode_bytes(&segment, cmap, &mut out);
                    }
                    i += 2;
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
        pos = et + 2;
    }
    out.trim().to_owned()
}

/// Extract UTF-8 text from 1-based page `page_number`. Returns empty bytes when
/// the page has no text or uses compressed/unsupported streams.
pub fn extract_page_text(pdf: &[u8], page_number: u32) -> Vec<u8> {
    if page_number == 0 || pdf.is_empty() {
        return Vec::new();
    }
    let objects = parse_objects(pdf);
    let root_id = objects.iter().find_map(|(&id, span)| {
        let body = &pdf[span.start..span.end];
        (find_bytes(body, b"/Type /Catalog", 0).is_some()
            || find_bytes(body, b"/Type/Catalog", 0).is_some())
        .then_some(id)
    });
    let Some(root_id) = root_id else {
        return Vec::new();
    };
    let root_span = objects[&root_id];
    let Some(pages_id) = parse_ref_after(&pdf[root_span.start..root_span.end], b"/Pages") else {
        return Vec::new();
    };
    let mut pages = Vec::new();
    collect_pages(pdf, &objects, pages_id, 0, &mut pages);
    let Some(&page_obj_id) = pages.get((page_number - 1) as usize) else {
        return Vec::new();
    };
    let Some(&page_span) = objects.get(&page_obj_id) else {
        return Vec::new();
    };
    let page_body = &pdf[page_span.start..page_span.end];
    let Some(content_id) = parse_ref_after(page_body, b"/Contents") else {
        return Vec::new();
    };
    let Some(&content_span) = objects.get(&content_id) else {
        return Vec::new();
    };
    let Some(stream) = stream_bytes(&pdf[content_span.start..content_span.end]) else {
        return Vec::new();
    };
    let cmap = parse_to_unicode(pdf, &objects);
    let extracted = extract_from_content_stream(stream, &cmap);
    if extracted.len() > MAX_CHUNK {
        return Vec::new();
    }
    extracted.into_bytes()
}

#[cfg(test)]
#[path = "../../../tests/probes/pdf_component/fixture.rs"]
mod fixture;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_page_text_from_fixture_and_returns_empty_for_textless_pages() {
        let pdf = fixture::sample(5);
        assert!(extract_page_text(&pdf, 1).is_empty());
        assert_eq!(extract_page_text(&pdf, 2), b"Page 2");
        assert_eq!(extract_page_text(&pdf, 3), b"Page 3");
        assert_eq!(extract_page_text(&pdf, 5), b"Page 5");
        assert!(extract_page_text(&pdf, 6).is_empty());
        assert!(extract_page_text(b"%PDF-1.7\ntruncated", 1).is_empty());
    }
}
