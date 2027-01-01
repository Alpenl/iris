//! Bounded in-worker PDF text extractor for platforms whose system PDF renderer
//! only rasterizes pages (Windows `Windows.Data.Pdf`). Parses uncompressed
//! page content streams (`BT ... Tj / TJ ... ET`) and optional `ToUnicode`
//! `beginbfchar` maps strictly within bounded CPU and memory budgets. Returns
//! an empty buffer (mapped to `PageText::Unavailable`) on compressed or complex
//! streams rather than guessing or allocating unboundedly.
#![cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]

use crate::protocol::{MAX_CHUNK, MAX_PAGES};
use std::collections::{HashMap, HashSet};

const MAX_OBJECTS_SCANNED: usize = 32_768;
const MAX_STREAM_SCAN_BYTES: usize = 512 * 1024;
const MAX_TEXT_OPS: usize = 16_384;

#[derive(Clone, Copy)]
struct ObjSpan {
    start: usize,
    end: usize,
}

/// Scans for the trailing byte of `needle` (rare in PDF keywords like `" obj"`,
/// `"endobj"`, `"endstream"`, `"beginbfchar"`) using a 32-byte auto-vectorized skip loop.
fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    let (&last, prefix) = needle.split_last()?;
    let plen = prefix.len();
    let mut at = from.checked_add(plen)?;
    while at < haystack.len() {
        let tail = &haystack[at..];
        let mut off = 0;
        while off + 32 <= tail.len() {
            let mut hit = 0u8;
            for &b in &tail[off..off + 32] {
                hit |= u8::from(b == last);
            }
            if hit != 0 {
                break;
            }
            off += 32;
        }
        let rel = tail[off..].iter().position(|&b| b == last)?;
        let end = at + off + rel;
        if haystack[end - plen..end] == *prefix {
            return Some(end - plen);
        }
        at = end + 1;
    }
    None
}

fn is_pdf_delim(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'/' | b'%')
}

fn parse_objects(pdf: &[u8]) -> (HashMap<u32, ObjSpan>, Option<u32>) {
    let (mut objects, mut root_id, mut pos) = (HashMap::new(), None, 0);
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
        let line_start = pdf[..obj_kw]
            .iter()
            .rposition(|&b| b == b'\n' || b == b'\r')
            .map_or(0, |i| i + 1);
        let obj_num = std::str::from_utf8(&pdf[line_start..obj_kw])
            .ok()
            .and_then(|s| {
                let mut parts = s.split_ascii_whitespace();
                let num: u32 = parts.next()?.parse().ok()?;
                let _gen: u32 = parts.next()?.parse().ok()?;
                parts.next().is_none().then_some(num)
            });
        let Some(end_kw) = find_bytes(pdf, b"endobj", after_kw) else {
            break;
        };
        if let Some(num) = obj_num {
            if root_id.is_none()
                && has_type(&pdf[after_kw..end_kw], b"/Type /Catalog", b"/Type/Catalog")
            {
                root_id = Some(num);
            }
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
    (objects, root_id)
}

fn stream_bytes(body: &[u8]) -> Option<&[u8]> {
    if find_bytes(body, b"/Filter", 0).is_some() {
        return None;
    }
    let mut start = find_bytes(body, b"stream", 0)? + 6;
    if body.get(start..start + 2) == Some(b"\r\n") {
        start += 2;
    } else if body.get(start) == Some(&b'\n') {
        start += 1;
    }
    let end = find_bytes(body, b"endstream", start)?;
    (end - start <= MAX_STREAM_SCAN_BYTES).then_some(&body[start..end])
}

fn parse_ref_after(slice: &[u8], key: &[u8]) -> Option<u32> {
    let idx = find_bytes(slice, key, 0)? + key.len();
    let mut parts = std::str::from_utf8(&slice[idx..])
        .ok()?
        .split_ascii_whitespace();
    let num: u32 = parts.next()?.parse().ok()?;
    let _gen: u32 = parts.next()?.parse().ok()?;
    parts.next()?.starts_with('R').then_some(num)
}

fn parse_ref_array_after(dict: &[u8], key: &[u8], limit: usize) -> Vec<u32> {
    let Some(k) = find_bytes(dict, key, 0) else {
        return Vec::new();
    };
    let rest = dict[k + key.len()..].trim_ascii_start();
    let Some(close) = rest
        .starts_with(b"[")
        .then(|| rest.iter().position(|&b| b == b']'))
        .flatten()
    else {
        return Vec::new();
    };
    let Ok(text) = std::str::from_utf8(&rest[1..close]) else {
        return Vec::new();
    };
    let tokens: Vec<&str> = text.split_ascii_whitespace().collect();
    let (mut out, mut i) = (Vec::new(), 0);
    while i + 2 < tokens.len() && out.len() < limit {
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

fn has_type(body: &[u8], spaced: &[u8], compact: &[u8]) -> bool {
    find_bytes(body, spaced, 0).is_some() || find_bytes(body, compact, 0).is_some()
}

fn collect_pages(
    pdf: &[u8],
    objects: &HashMap<u32, ObjSpan>,
    node_id: u32,
    depth: usize,
    visited: &mut HashSet<u32>,
    pages: &mut Vec<u32>,
) {
    if depth > 16 || pages.len() >= MAX_PAGES as usize || !visited.insert(node_id) {
        return;
    }
    let Some(&span) = objects.get(&node_id) else {
        return;
    };
    let body = &pdf[span.start..span.end];
    if has_type(body, b"/Type /Pages", b"/Type/Pages") {
        for kid in parse_ref_array_after(body, b"/Kids", MAX_PAGES as usize) {
            collect_pages(pdf, objects, kid, depth + 1, visited, pages);
        }
    } else if has_type(body, b"/Type /Page", b"/Type/Page") {
        pages.push(node_id);
    }
}

fn parse_to_unicode(pdf: &[u8], objects: &HashMap<u32, ObjSpan>) -> HashMap<u8, char> {
    let mut cmap = HashMap::new();
    for &span in objects.values() {
        let Some(stream) = stream_bytes(&pdf[span.start..span.end]) else {
            continue;
        };
        if find_bytes(stream, b"beginbfchar", 0).is_none() {
            continue;
        }
        let Ok(text) = std::str::from_utf8(stream) else {
            continue;
        };
        let mut inside = false;
        for line in text.lines().map(str::trim) {
            if line.ends_with("beginbfchar") {
                inside = true;
            } else if line == "endbfchar" {
                inside = false;
            } else if inside {
                let mut parts = line.split_ascii_whitespace();
                let (Some(src), Some(dst)) = (parts.next(), parts.next()) else {
                    continue;
                };
                let s = src.trim_start_matches('<').trim_end_matches('>');
                let d = dst.trim_start_matches('<').trim_end_matches('>');
                if s.len() == 2
                    && d.len() == 4
                    && let (Ok(code), Ok(cp)) =
                        (u8::from_str_radix(s, 16), u32::from_str_radix(d, 16))
                    && let Some(ch) = char::from_u32(cp)
                {
                    cmap.insert(code, ch);
                }
            }
        }
    }
    cmap
}

fn decode_bytes(raw: &[u8], cmap: &HashMap<u8, char>, out: &mut String) {
    let empty = cmap.is_empty();
    for &b in raw {
        let ch = if !empty && let Some(&mapped) = cmap.get(&b) {
            mapped
        } else if matches!(b, 0x20..=0x7e | b'\n' | b'\r' | b'\t') {
            char::from(b)
        } else {
            continue;
        };
        if out.len() + ch.len_utf8() > MAX_CHUNK {
            break;
        }
        out.push(ch);
    }
}

fn push_bounded(out: &mut Vec<u8>, b: u8) {
    if out.len() < MAX_CHUNK {
        out.push(b);
    }
}

fn parse_literal_into(data: &[u8], start: usize, out: &mut Vec<u8>) -> Option<usize> {
    let (mut i, mut depth, mark) = (start + 1, 1usize, out.len());
    while i < data.len() {
        match data[i] {
            b'\\' => {
                i += 1;
                let &esc = data.get(i)?;
                let ch = match esc {
                    // ISO 32000 §7.3.4.2: backslash + line break is a line continuation.
                    b'\r' => {
                        i += usize::from(data.get(i + 1) == Some(&b'\n'));
                        None
                    }
                    b'\n' => None,
                    b'n' => Some(b'\n'),
                    b'r' => Some(b'\r'),
                    b't' => Some(b'\t'),
                    b'b' => Some(0x08),
                    b'f' => Some(0x0c),
                    b'0'..=b'7' => {
                        let mut val = esc - b'0';
                        for _ in 0..2 {
                            let Some(&d @ b'0'..=b'7') = data.get(i + 1) else {
                                break;
                            };
                            i += 1;
                            val = val.wrapping_mul(8).wrapping_add(d - b'0');
                        }
                        Some(val)
                    }
                    b => Some(b),
                };
                if let Some(b) = ch {
                    push_bounded(out, b);
                }
            }
            b'(' => {
                depth += 1;
                push_bounded(out, b'(');
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
                push_bounded(out, b')');
            }
            b => push_bounded(out, b),
        }
        i += 1;
    }
    out.truncate(mark);
    None
}

fn parse_hex_into(data: &[u8], start: usize, out: &mut Vec<u8>) -> Option<usize> {
    let end = data[start + 1..].iter().position(|&b| b == b'>')? + start + 1;
    let mut hi: Option<u8> = None;
    for &b in &data[start + 1..end] {
        let nib = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => continue,
        };
        if let Some(h) = hi.take() {
            push_bounded(out, (h << 4) | nib);
        } else {
            hi = Some(nib);
        }
    }
    if let Some(h) = hi {
        push_bounded(out, h << 4);
    }
    Some(end + 1)
}

/// Single-pass lexical scanner respecting PDF strings, hex strings, and comments
/// so literal text containing `"BT"` or `"ET"` is never misparsed as an operator.
fn extract_from_content_stream(stream: &[u8], cmap: &HashMap<u8, char>, out: &mut String) {
    let (mut i, mut in_text, mut ops) = (0usize, false, 0usize);
    let mut pending = Vec::new();
    while i < stream.len() && ops < MAX_TEXT_OPS && out.len() < MAX_CHUNK {
        match stream[i] {
            b'%' => {
                let tail = &stream[i..];
                i += tail
                    .iter()
                    .position(|&b| b == b'\n' || b == b'\r')
                    .unwrap_or(tail.len());
            }
            b'(' | b'<' if stream.get(i..i + 2) != Some(b"<<") => {
                let mark = pending.len();
                let next = if stream[i] == b'(' {
                    parse_literal_into(stream, i, &mut pending)
                } else {
                    parse_hex_into(stream, i, &mut pending)
                };
                if let Some(next) = next {
                    if !in_text {
                        pending.truncate(mark);
                    }
                    i = next;
                    continue;
                }
                // Unterminated literal or hex string consumes through EOF (strict O(N)).
                break;
            }
            b'<' => {
                i += 2;
                continue;
            }
            b if !is_pdf_delim(b) => {
                let start = i;
                while i < stream.len() && !is_pdf_delim(stream[i]) {
                    i += 1;
                }
                match &stream[start..i] {
                    b"BT" => {
                        in_text = true;
                        pending.clear();
                    }
                    b"ET" => {
                        in_text = false;
                        pending.clear();
                    }
                    b"Tj" | b"TJ" if in_text => {
                        ops += 1;
                        if !pending.is_empty() {
                            if !out.is_empty()
                                && !out.ends_with([' ', '\n'])
                                && out.len() < MAX_CHUNK
                            {
                                out.push('\n');
                            }
                            decode_bytes(&pending, cmap, out);
                            pending.clear();
                        }
                    }
                    _ => {}
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
}

/// Extract UTF-8 text from 1-based page `page_number`. Returns empty bytes when
/// the page has no text or uses compressed/unsupported streams.
pub fn extract_page_text(pdf: &[u8], page_number: u32) -> Vec<u8> {
    if page_number == 0 || pdf.is_empty() {
        return Vec::new();
    }
    let (objects, Some(root_id)) = parse_objects(pdf) else {
        return Vec::new();
    };
    let root_span = objects[&root_id];
    let Some(pages_id) = parse_ref_after(&pdf[root_span.start..root_span.end], b"/Pages") else {
        return Vec::new();
    };
    let (mut pages, mut visited) = (Vec::new(), HashSet::new());
    collect_pages(pdf, &objects, pages_id, 0, &mut visited, &mut pages);
    let Some(&page_span) = pages
        .get((page_number - 1) as usize)
        .and_then(|id| objects.get(id))
    else {
        return Vec::new();
    };
    let page_body = &pdf[page_span.start..page_span.end];
    let content_ids = parse_ref_after(page_body, b"/Contents")
        .map(|id| vec![id])
        .unwrap_or_else(|| parse_ref_array_after(page_body, b"/Contents", 64));
    if content_ids.is_empty() {
        return Vec::new();
    }
    let cmap = parse_to_unicode(pdf, &objects);
    let mut out = String::new();
    for id in content_ids {
        let Some(&span) = objects.get(&id) else {
            continue;
        };
        let Some(stream) = stream_bytes(&pdf[span.start..span.end]) else {
            return Vec::new();
        };
        extract_from_content_stream(stream, &cmap, &mut out);
    }
    let trimmed = out.trim();
    if trimmed.len() > MAX_CHUNK {
        return Vec::new();
    }
    trimmed.as_bytes().to_vec()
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

    #[test]
    fn handles_cyclic_pages_et_in_strings_line_continuations_and_contents_array() {
        let cyclic = b"%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Kids [2 0 R 2 0 R 2 0 R 2 0 R 2 0 R 2 0 R 2 0 R 2 0 R] >> endobj\n";
        assert!(extract_page_text(cyclic, 1).is_empty());

        let pdf = b"%PDF-1.7\n\
            1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
            3 0 obj << /Type /Page /Parent 2 0 R /Contents [4 0 R 5 0 R] >> endobj\n\
            4 0 obj << >> stream\nBT % ET in comment\n(GET READY \\\r\nSUBTLE) Tj (AFTER ET) Tj ET\nendstream endobj\n\
            5 0 obj << >> stream\nBT <4869> Tj ET\nendstream endobj\n";
        assert_eq!(extract_page_text(pdf, 1), b"GET READY SUBTLE\nAFTER ET\nHi");

        let mut cmap = HashMap::new();
        cmap.insert(0x01, '山');
        let mut out = "a".repeat(MAX_CHUNK - 1);
        decode_bytes(&[0x01], &cmap, &mut out);
        assert_eq!(out.len(), MAX_CHUNK - 1);

        // Pathological 512 KiB unclosed `(` / `<` streams must stay strictly O(N).
        let empty = HashMap::new();
        for bad in [
            format!("BT {}", "(".repeat(512 * 1024)),
            format!("BT {}a)", "(".repeat(512 * 1024)),
            format!("BT {}", "< ".repeat(256 * 1024)),
        ] {
            let mut extracted = String::new();
            extract_from_content_stream(bad.as_bytes(), &empty, &mut extracted);
            assert!(extracted.is_empty());
        }
    }

    #[test]
    #[ignore]
    fn bench_pdf_text() {
        use std::{hint::black_box as bb, time::Instant};
        let sample = fixture::sample(80);
        let t = Instant::now();
        for _ in 0..50 {
            bb(extract_page_text(&sample, 40));
            bb(extract_page_text(&sample, 80));
        }
        println!("pdf_text_80p_x100: {:?}", t.elapsed());

        let mut stream = String::from("BT /F1 12 Tf ");
        for i in 0..2000 {
            stream.push_str(&format!(
                "(Line {i} Hello World) Tj <48656C6C6F20576F726C64> Tj "
            ));
        }
        stream.push_str("ET");
        let pdf = format!(
            "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
             2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
             3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R >> endobj\n\
             4 0 obj << /Length {} >> stream\n{stream}\nendstream endobj\n%%EOF\n",
            stream.len()
        )
        .into_bytes();
        let t = Instant::now();
        for _ in 0..50 {
            bb(extract_page_text(&pdf, 1));
        }
        println!("pdf_text_large_stream_x50: {:?}", t.elapsed());
    }
}
