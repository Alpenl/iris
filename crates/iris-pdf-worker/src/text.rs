//! Bounded in-worker PDF text extractor for platforms whose system PDF renderer
//! only rasterizes pages (Windows `Windows.Data.Pdf`). Uses an O(1) `xref`
//! table index (with flat linear fallback for `xref`-less fragments), `/Count`-
//! guided page-tree traversal, scoped `/ToUnicode` `[u32; 256]` lookup tables
//! (`beginbfchar` + `beginbfrange`), and single-pass lexical scanning of
//! uncompressed content streams (`BT ... Tj / TJ / ' / " ... ET`).
#![cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]

use crate::protocol::{MAX_CHUNK, MAX_PAGES};

const MAX_OBJECTS: usize = 32_768;
const MAX_STREAM_BYTES: usize = 512 * 1024;
const MAX_DICT_BYTES: usize = 64 * 1024;
const MAX_TEXT_OPS: usize = 16_384;
const UNMAPPED: u32 = u32::MAX;

const HEX_NIBBLE: [u8; 256] = {
    let (mut t, mut i) = ([0xFF; 256], 0usize);
    while i < 10 {
        t[b'0' as usize + i] = i as u8;
        i += 1;
    }
    let mut i = 0usize;
    while i < 6 {
        t[b'a' as usize + i] = (10 + i) as u8;
        t[b'A' as usize + i] = (10 + i) as u8;
        i += 1;
    }
    t
};

#[inline]
fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    let (&last, prefix) = needle.split_last()?;
    let (plen, mut at) = (prefix.len(), from.checked_add(prefix.len())?);
    while at < haystack.len() {
        let (tail, mut off) = (&haystack[at..], 0);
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
        let end = at + off + tail[off..].iter().position(|&b| b == last)?;
        if haystack[end - plen..end] == *prefix {
            return Some(end - plen);
        }
        at = end + 1;
    }
    None
}

#[inline]
fn is_delim(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'/' | b'%')
}

#[inline]
fn skip_ws(s: &[u8], mut i: usize) -> usize {
    while i < s.len() {
        if s[i].is_ascii_whitespace() {
            i += 1;
        } else if s[i] == b'%' {
            while i < s.len() && !matches!(s[i], b'\n' | b'\r') {
                i += 1;
            }
        } else {
            break;
        }
    }
    i
}

#[inline]
fn parse_u32_at(s: &[u8], mut i: usize) -> Option<(u32, usize)> {
    let (start, mut val) = (i, 0u32);
    while i < s.len() && s[i].is_ascii_digit() {
        val = val.checked_mul(10)?.checked_add(u32::from(s[i] - b'0'))?;
        i += 1;
    }
    (i > start && (i == s.len() || is_delim(s[i]))).then_some((val, i))
}

#[inline]
fn parse_ref_at(s: &[u8], i: usize) -> Option<(u32, usize)> {
    let (num, i1) = parse_u32_at(s, i)?;
    let (_, i2) = parse_u32_at(s, skip_ws(s, i1))?;
    let i3 = skip_ws(s, i2);
    (s.get(i3) == Some(&b'R') && s.get(i3 + 1).is_none_or(|&b| is_delim(b)))
        .then_some((num, i3 + 1))
}

fn find_dict_key(dict: &[u8], key: &[u8], mut from: usize) -> Option<usize> {
    while let Some(pos) = find_bytes(dict, key, from) {
        let after = pos + key.len();
        if dict.get(after).is_none_or(|&b| is_delim(b)) {
            return Some(after);
        }
        from = pos + 1;
    }
    None
}

fn has_pdf_type(dict: &[u8], expected: &[u8]) -> bool {
    let mut from = 0;
    while let Some(after) = find_dict_key(dict, b"/Type", from) {
        let i = skip_ws(dict, after);
        let end = i + 1 + expected.len();
        if dict.get(i) == Some(&b'/')
            && dict.get(i + 1..end) == Some(expected)
            && dict.get(end).is_none_or(|&b| is_delim(b))
        {
            return true;
        }
        from = after;
    }
    false
}

fn parse_ref_after(dict: &[u8], key: &[u8]) -> Option<u32> {
    let mut from = 0;
    while let Some(after) = find_dict_key(dict, key, from) {
        if let Some((num, _)) = parse_ref_at(dict, skip_ws(dict, after)) {
            return Some(num);
        }
        from = after;
    }
    None
}

fn parse_direct_u32_after(dict: &[u8], key: &[u8]) -> Option<u32> {
    let i = skip_ws(dict, find_dict_key(dict, key, 0)?);
    parse_ref_at(dict, i)
        .is_none()
        .then(|| parse_u32_at(dict, i).map(|(n, _)| n))
        .flatten()
}

fn for_each_ref_in_array<T>(
    dict: &[u8],
    key: &[u8],
    limit: usize,
    mut visit: impl FnMut(u32) -> Option<T>,
) -> Option<T> {
    let mut i = skip_ws(dict, find_dict_key(dict, key, 0)?);
    if dict.get(i) != Some(&b'[') {
        return None;
    }
    let mut seen = 0usize;
    i += 1;
    while i < dict.len() && seen < limit {
        i = skip_ws(dict, i);
        if i >= dict.len() || dict[i] == b']' {
            break;
        }
        if let Some((num, next)) = parse_ref_at(dict, i) {
            seen += 1;
            if let Some(done) = visit(num) {
                return Some(done);
            }
            i = next;
        } else {
            i += 1;
            while i < dict.len() && !is_delim(dict[i]) {
                i += 1;
            }
        }
    }
    None
}

/// Scans `<< ... >>` starting at `start`, returning `(dict_slice, end_offset_in_s)`.
fn dict_span_at(s: &[u8], start: usize) -> Option<(&[u8], usize)> {
    if s.get(start..start + 2) != Some(b"<<") {
        return None;
    }
    let (mut p, mut depth) = (start, 0usize);
    while p + 1 < s.len() {
        match s[p] {
            b'%' => p = skip_ws(s, p),
            b'(' => {
                let mut sd = 1usize;
                p += 1;
                while p < s.len() && sd > 0 {
                    match s[p] {
                        b'\\' => p += 1,
                        b'(' => sd += 1,
                        b')' => sd -= 1,
                        _ => {}
                    }
                    p += 1;
                }
            }
            b'<' if s[p + 1] == b'<' => (depth, p) = (depth + 1, p + 2),
            b'>' if s[p + 1] == b'>' => {
                depth -= 1;
                p += 2;
                if depth == 0 {
                    return Some((&s[start..p], p));
                }
            }
            _ => p += 1,
        }
    }
    Some((&s[start..], s.len()))
}

fn object_dict_and_after(body: &[u8]) -> (&[u8], usize) {
    let head = &body[..body.len().min(MAX_DICT_BYTES)];
    if let Some(res) = dict_span_at(head, skip_ws(head, 0)) {
        return res;
    }
    let end = find_bytes(head, b"endobj", 0).unwrap_or(head.len());
    (&head[..end], end)
}

fn stream_start_after_dict(body: &[u8], after_dict: usize) -> Option<usize> {
    let kw = skip_ws(body, after_dict);
    if body.get(kw..kw + 6) != Some(b"stream") {
        return None;
    }
    if body.get(kw + 6..kw + 8) == Some(b"\r\n") {
        Some(kw + 8)
    } else if body.get(kw + 6) == Some(&b'\n') {
        Some(kw + 7)
    } else {
        None
    }
}

fn extract_uncompressed_stream(body: &[u8]) -> Option<&[u8]> {
    let (dict, after_dict) = object_dict_and_after(body);
    let start = stream_start_after_dict(body, after_dict)?;
    if find_dict_key(dict, b"/Filter", 0).is_some() {
        return None;
    }
    if let Some(len) = parse_direct_u32_after(dict, b"/Length").map(|n| n as usize)
        && len <= MAX_STREAM_BYTES
        && let Some(tail) = body.get(start + len..)
    {
        let tail = tail
            .strip_prefix(b"\r\n")
            .or_else(|| tail.strip_prefix(b"\n"))
            .unwrap_or(tail);
        if tail.starts_with(b"endstream") && tail.get(9).is_none_or(|&b| is_delim(b)) {
            return Some(&body[start..start + len]);
        }
    }
    let cap = body.len().min(start + MAX_STREAM_BYTES + 16);
    let mut end = find_bytes(&body[..cap], b"endstream", start)?;
    if end >= start + 2 && &body[end - 2..end] == b"\r\n" {
        end -= 2;
    } else if end > start && matches!(body[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    (end - start <= MAX_STREAM_BYTES).then_some(&body[start..end])
}

#[derive(Clone, Copy, Default)]
struct XrefSub {
    first: u32,
    count: u32,
    rows_off: usize,
}

struct PdfDoc<'a> {
    pdf: &'a [u8],
    xref: Option<([XrefSub; 8], usize, u32)>,
    spans: Vec<(u32, u32)>,
    linear_root: Option<u32>,
    linear_ready: bool,
}

impl<'a> PdfDoc<'a> {
    fn new(pdf: &'a [u8]) -> Self {
        Self {
            pdf,
            xref: Self::parse_xref(pdf),
            spans: Vec::new(),
            linear_root: None,
            linear_ready: false,
        }
    }

    fn parse_xref(pdf: &[u8]) -> Option<([XrefSub; 8], usize, u32)> {
        let tail_start = pdf.len().saturating_sub(2048);
        let (tail, mut sx, mut search) = (&pdf[tail_start..], None, 0);
        while let Some(pos) = find_bytes(tail, b"startxref", search) {
            sx = Some(tail_start + pos + 9);
            search = pos + 9;
        }
        let xp = parse_u32_at(pdf, skip_ws(pdf, sx?))?.0 as usize;
        if pdf.get(xp..xp + 4) != Some(b"xref")
            || !pdf.get(xp + 4).is_some_and(u8::is_ascii_whitespace)
        {
            return None;
        }
        let (mut i, mut subs, mut n) = (skip_ws(pdf, xp + 4), [XrefSub::default(); 8], 0);
        while i < pdf.len() {
            if pdf.get(i..i + 7) == Some(b"trailer") && pdf.get(i + 7).is_none_or(|&b| is_delim(b))
            {
                let root = parse_ref_after(&pdf[i + 7..pdf.len().min(i + 4096)], b"/Root")?;
                return (n > 0).then_some((subs, n, root));
            }
            if n >= subs.len() {
                return None;
            }
            let (first, i1) = parse_u32_at(pdf, i)?;
            let (count, mut row) = parse_u32_at(pdf, skip_ws(pdf, i1))?;
            if count as usize > MAX_OBJECTS {
                return None;
            }
            while row < pdf.len() && matches!(pdf[row], b' ' | b'\t') {
                row += 1;
            }
            row += if pdf.get(row..row + 2) == Some(b"\r\n") {
                2
            } else if matches!(pdf.get(row), Some(b'\n' | b'\r')) {
                1
            } else {
                return None;
            };
            let next = row.checked_add((count as usize).checked_mul(20)?)?;
            if next > pdf.len() {
                return None;
            }
            subs[n] = XrefSub {
                first,
                count,
                rows_off: row,
            };
            n += 1;
            i = skip_ws(pdf, next);
        }
        None
    }

    fn xref_body(&self, id: u32) -> Option<&'a [u8]> {
        let (subs, len, _) = self.xref.as_ref()?;
        for sub in &subs[..*len] {
            if id >= sub.first && id - sub.first < sub.count {
                let row = self
                    .pdf
                    .get(sub.rows_off + ((id - sub.first) as usize) * 20..)?;
                if row.len() < 20 || row[17] != b'n' || !row[..10].iter().all(u8::is_ascii_digit) {
                    return None;
                }
                let off = row[..10].iter().try_fold(0usize, |v, &d| {
                    v.checked_mul(10)?.checked_add((d - b'0') as usize)
                })?;
                let s = self.pdf.get(off..)?;
                let (actual, i1) = parse_u32_at(s, skip_ws(s, 0))?;
                let (_, i2) = parse_u32_at(s, skip_ws(s, i1))?;
                let i3 = skip_ws(s, i2);
                return (actual == id
                    && s.get(i3..i3 + 3) == Some(b"obj")
                    && s.get(i3 + 3).is_some_and(|&b| is_delim(b)))
                .then(|| &s[i3 + 3..]);
            }
        }
        None
    }

    fn ensure_linear(&mut self) {
        if self.linear_ready || self.pdf.len() > u32::MAX as usize {
            self.linear_ready = true;
            return;
        }
        self.linear_ready = true;
        let (pdf, mut pos, mut count) = (self.pdf, 0usize, 0usize);
        while pos < pdf.len() && count < MAX_OBJECTS {
            let Some(obj_kw) = find_bytes(pdf, b" obj", pos) else {
                break;
            };
            let after_kw = obj_kw + 4;
            if after_kw >= pdf.len() || !is_delim(pdf[after_kw]) {
                pos = after_kw;
                continue;
            }
            let line_start = pdf[..obj_kw]
                .iter()
                .rposition(|&b| matches!(b, b'\n' | b'\r' | b'>'))
                .map_or(0, |i| i + 1);
            let head = &pdf[line_start..obj_kw];
            let obj_num = parse_u32_at(head, skip_ws(head, 0)).and_then(|(num, i1)| {
                let (_, i2) = parse_u32_at(head, skip_ws(head, i1))?;
                (skip_ws(head, i2) == head.len()).then_some(num)
            });
            let (dict, after_dict) = object_dict_and_after(&pdf[after_kw..]);
            let end_from = stream_start_after_dict(&pdf[after_kw..], after_dict)
                .zip(parse_direct_u32_after(dict, b"/Length"))
                .map_or(after_kw, |(s_off, len)| {
                    (after_kw + s_off)
                        .saturating_add(len as usize)
                        .min(pdf.len())
                });
            let Some(end_kw) = find_bytes(pdf, b"endobj", end_from).or_else(|| {
                (end_from > after_kw)
                    .then(|| find_bytes(pdf, b"endobj", after_kw))
                    .flatten()
            }) else {
                break;
            };
            if let Some(num) = obj_num.filter(|&n| (n as usize) < MAX_OBJECTS) {
                count += 1;
                if self.linear_root.is_none() && has_pdf_type(dict, b"Catalog") {
                    self.linear_root = Some(num);
                }
                let idx = num as usize;
                if self.spans.len() <= idx {
                    self.spans.resize(idx + 1, (0, 0));
                }
                self.spans[idx] = (after_kw as u32, end_kw as u32);
            }
            pos = end_kw + 6;
        }
    }

    fn root_id(&mut self) -> Option<u32> {
        if let Some((_, _, root)) = self.xref
            && let Some(body) = self.xref_body(root)
            && has_pdf_type(object_dict_and_after(body).0, b"Catalog")
        {
            return Some(root);
        }
        self.xref = None;
        self.ensure_linear();
        self.linear_root
    }

    fn obj_body(&mut self, id: u32) -> Option<&'a [u8]> {
        if self.xref.is_some() {
            if let Some(b) = self.xref_body(id) {
                return Some(b);
            }
            self.xref = None;
        }
        self.ensure_linear();
        let &(s, e) = self.spans.get(id as usize)?;
        (s < e).then(|| &self.pdf[s as usize..e as usize])
    }

    fn obj_dict(&mut self, id: u32) -> Option<&'a [u8]> {
        self.obj_body(id).map(|b| object_dict_and_after(b).0)
    }
}

#[inline]
fn mark_visited(bits: &mut [u64; MAX_OBJECTS / 64], id: u32) -> bool {
    let idx = id as usize;
    if idx >= MAX_OBJECTS {
        return false;
    }
    let (word, mask) = (&mut bits[idx >> 6], 1u64 << (idx & 63));
    let fresh = (*word & mask) == 0;
    *word |= mask;
    fresh
}

fn resolve_subdict<'a>(doc: &mut PdfDoc<'a>, dict: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    if let Some(id) = parse_ref_after(dict, key) {
        return doc.obj_dict(id);
    }
    dict_span_at(dict, skip_ws(dict, find_dict_key(dict, key, 0)?)).map(|(d, _)| d)
}

fn find_nth_page<'a>(
    doc: &mut PdfDoc<'a>,
    node_id: u32,
    rem: &mut u32,
    depth: usize,
    trust_count: bool,
    inherited_res: Option<&'a [u8]>,
    visited: &mut [u64; MAX_OBJECTS / 64],
) -> Option<(&'a [u8], Option<&'a [u8]>)> {
    if depth > 16 || !mark_visited(visited, node_id) {
        return None;
    }
    let body = doc.obj_body(node_id)?;
    if *rem > 0 && has_pdf_type(&body[..body.len().min(64)], b"Page") {
        *rem -= 1;
        return None;
    }
    let dict = object_dict_and_after(body).0;
    if has_pdf_type(dict, b"Page") {
        if *rem == 0 {
            return Some((
                dict,
                resolve_subdict(doc, dict, b"/Resources").or(inherited_res),
            ));
        }
        *rem -= 1;
        return None;
    }
    if !has_pdf_type(dict, b"Pages") {
        return None;
    }
    if trust_count
        && depth > 0
        && let Some(sub) = parse_direct_u32_after(dict, b"/Count")
        && *rem >= sub
    {
        *rem -= sub;
        return None;
    }
    let res = resolve_subdict(doc, dict, b"/Resources").or(inherited_res);
    for_each_ref_in_array(dict, b"/Kids", MAX_PAGES as usize, |kid| {
        find_nth_page(doc, kid, rem, depth + 1, trust_count, res, visited)
    })
}

struct CMap {
    table: [u32; 256],
    active: bool,
}

impl CMap {
    fn new() -> Self {
        Self {
            table: [UNMAPPED; 256],
            active: false,
        }
    }

    fn insert(&mut self, code: u8, ch: char) {
        self.table[code as usize] = ch as u32;
        self.active = true;
    }

    fn parse_stream(&mut self, stream: &[u8]) {
        let probe = &stream[..stream.len().min(2048)];
        if find_bytes(probe, b"beginbf", 0).is_none()
            && find_bytes(probe, b"begincmap", 0).is_none()
        {
            return;
        }
        let Ok(text) = std::str::from_utf8(stream) else {
            return;
        };
        let parse_code = |t: &str| {
            let h = t.strip_prefix('<')?.strip_suffix('>')?;
            match h.len() {
                2 => u8::from_str_radix(h, 16).ok(),
                4 if h.starts_with("00") => u8::from_str_radix(&h[2..], 16).ok(),
                _ => None,
            }
        };
        let parse_cp = |t: &str| {
            let h = t.strip_prefix('<')?.strip_suffix('>')?;
            matches!(h.len(), 4 | 6 | 8)
                .then(|| u32::from_str_radix(h, 16).ok())
                .flatten()
        };
        let mut mode = 0u8;
        for line in text.lines().map(str::trim) {
            if line.ends_with("beginbfchar") {
                mode = 1;
            } else if line.ends_with("beginbfrange") {
                mode = 2;
            } else if matches!(line, "endbfchar" | "endbfrange") {
                mode = 0;
            } else if mode == 1 {
                let mut p = line.split_ascii_whitespace();
                if let (Some(s), Some(d)) = (p.next(), p.next())
                    && let (Some(c), Some(cp)) = (parse_code(s), parse_cp(d))
                    && let Some(ch) = char::from_u32(cp)
                {
                    self.insert(c, ch);
                }
            } else if mode == 2 {
                let mut p = line.split_ascii_whitespace();
                if let (Some(lo_s), Some(hi_s), Some(d_s)) = (p.next(), p.next(), p.next())
                    && let (Some(lo), Some(hi), Some(base)) =
                        (parse_code(lo_s), parse_code(hi_s), parse_cp(d_s))
                    && lo <= hi
                {
                    for step in 0..=u32::from(hi - lo) {
                        if let Some(ch) = char::from_u32(base.saturating_add(step)) {
                            self.insert(lo + step as u8, ch);
                        }
                    }
                }
            }
        }
    }
}

fn build_page_cmap<'a>(doc: &mut PdfDoc<'a>, res: Option<&'a [u8]>) -> CMap {
    fn feed(
        doc: &mut PdfDoc<'_>,
        id: u32,
        seen: &mut [u64; MAX_OBJECTS / 64],
        cmap: &mut CMap,
        found: &mut bool,
    ) {
        if mark_visited(seen, id)
            && let Some(stream) = doc.obj_body(id).and_then(extract_uncompressed_stream)
        {
            *found = true;
            cmap.parse_stream(stream);
        }
    }
    let (mut cmap, mut seen, mut found_any) = (CMap::new(), [0u64; MAX_OBJECTS / 64], false);
    if let Some(res) = res {
        if let Some(id) = parse_ref_after(res, b"/ToUnicode") {
            feed(doc, id, &mut seen, &mut cmap, &mut found_any);
        }
        if let Some(fdict) = resolve_subdict(doc, res, b"/Font") {
            if let Some(id) = parse_ref_after(fdict, b"/ToUnicode") {
                feed(doc, id, &mut seen, &mut cmap, &mut found_any);
            }
            let mut i = 0usize;
            while i < fdict.len() {
                i = skip_ws(fdict, i);
                if let Some((fid, next)) = parse_ref_at(fdict, i) {
                    if let Some(tu) = doc
                        .obj_dict(fid)
                        .and_then(|d| parse_ref_after(d, b"/ToUnicode"))
                    {
                        feed(doc, tu, &mut seen, &mut cmap, &mut found_any);
                    }
                    i = next;
                } else {
                    i += 1;
                }
            }
        }
    }
    if !found_any {
        doc.ensure_linear();
        for id in 0..doc.spans.len() as u32 {
            feed(doc, id, &mut seen, &mut cmap, &mut found_any);
        }
    }
    cmap
}

fn decode_bytes(raw: &[u8], cmap: &CMap, out: &mut String) {
    if !cmap.active {
        let mut i = 0usize;
        while i < raw.len() && out.len() < MAX_CHUNK {
            let start = i;
            while i < raw.len() && matches!(raw[i], 0x20..=0x7e | b'\n' | b'\r' | b'\t') {
                i += 1;
            }
            if i > start {
                let cap = (MAX_CHUNK - out.len()).min(i - start);
                // SAFETY: Every byte in `raw[start..start + cap]` was checked as 7-bit ASCII above.
                out.push_str(unsafe { std::str::from_utf8_unchecked(&raw[start..start + cap]) });
            }
            i += 1;
        }
        return;
    }
    for &b in raw {
        let mapped = cmap.table[b as usize];
        let ch = if mapped != UNMAPPED
            && let Some(c) = char::from_u32(mapped)
        {
            c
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

#[inline]
fn push_bounded(out: &mut Vec<u8>, b: u8) {
    if out.len() < MAX_CHUNK {
        out.push(b);
    }
}

fn parse_literal_into(data: &[u8], start: usize, out: &mut Vec<u8>) -> Option<usize> {
    let (mut i, mut depth, mark) = (start + 1, 1usize, out.len());
    while i < data.len() {
        let run = i;
        while i < data.len() && !matches!(data[i], b'\\' | b'(' | b')') {
            i += 1;
        }
        if i > run {
            let rem = MAX_CHUNK.saturating_sub(out.len());
            if rem > 0 {
                out.extend_from_slice(&data[run..run + (i - run).min(rem)]);
            }
            if i >= data.len() {
                break;
            }
        }
        match data[i] {
            b'\\' => {
                i += 1;
                let ch = match *data.get(i)? {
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
                    esc @ b'0'..=b'7' => {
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
            b'(' => (depth, _) = (depth + 1, push_bounded(out, b'(')),
            b')' if depth == 1 => return Some(i + 1),
            b')' => (depth, _) = (depth - 1, push_bounded(out, b')')),
            _ => unreachable!(),
        }
        i += 1;
    }
    out.truncate(mark);
    None
}

fn parse_hex_into(data: &[u8], start: usize, out: &mut Vec<u8>) -> Option<usize> {
    let body = &data[start + 1..];
    let rel_end = body.iter().position(|&b| b == b'>')?;
    let mut nibs = body[..rel_end]
        .iter()
        .map(|&b| HEX_NIBBLE[b as usize])
        .filter(|&n| n != 0xFF);
    while let Some(hi) = nibs.next() {
        push_bounded(out, (hi << 4) | nibs.next().unwrap_or(0));
    }
    Some(start + 2 + rel_end)
}

#[inline]
fn is_tj_word_gap(tok: &[u8]) -> bool {
    let Some(rest) = tok.strip_prefix(b"-") else {
        return false;
    };
    let int_part = rest.split(|&b| b == b'.').next().unwrap_or(rest);
    !int_part.is_empty()
        && int_part.iter().all(u8::is_ascii_digit)
        && int_part.iter().fold(0u32, |v, &d| {
            v.saturating_mul(10).saturating_add(u32::from(d - b'0'))
        }) > 120
}

fn extract_from_content_stream(stream: &[u8], cmap: &CMap, out: &mut String) {
    let (mut i, mut in_text, mut in_array, mut ops) = (0usize, false, false, 0usize);
    let mut pending = Vec::with_capacity(256);
    while i < stream.len() && ops < MAX_TEXT_OPS && out.len() < MAX_CHUNK {
        match stream[i] {
            b'%' => i = skip_ws(stream, i),
            b'[' => (in_array, i) = (true, i + 1),
            b']' => (in_array, i) = (false, i + 1),
            b'(' | b'<' if stream.get(i..i + 2) != Some(b"<<") => {
                let mark = pending.len();
                let next = if stream[i] == b'(' {
                    parse_literal_into(stream, i, &mut pending)
                } else {
                    parse_hex_into(stream, i, &mut pending)
                };
                let Some(next) = next else { break };
                if !in_text {
                    pending.truncate(mark);
                }
                i = next;
            }
            b'<' => i += 2,
            b if !is_delim(b) => {
                let start = i;
                while i < stream.len() && !is_delim(stream[i]) {
                    i += 1;
                }
                match &stream[start..i] {
                    b"BT" => (in_text, in_array, _) = (true, false, pending.clear()),
                    b"ET" => (in_text, in_array, _) = (false, false, pending.clear()),
                    b"Tj" | b"TJ" | b"'" | b"\"" if in_text => {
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
                    tok if in_text
                        && in_array
                        && !pending.is_empty()
                        && !pending.ends_with(b" ")
                        && is_tj_word_gap(tok) =>
                    {
                        push_bounded(&mut pending, b' ');
                    }
                    _ => {}
                }
            }
            _ => i += 1,
        }
    }
}

/// Extract UTF-8 text from 1-based page `page_number`. Returns empty bytes when
/// the page has no text or uses compressed/unsupported streams.
pub fn extract_page_text(pdf: &[u8], page_number: u32) -> Vec<u8> {
    if !(1..=MAX_PAGES).contains(&page_number) || pdf.is_empty() {
        return Vec::new();
    }
    let mut doc = PdfDoc::new(pdf);
    let Some(pages_id) = doc
        .root_id()
        .and_then(|id| doc.obj_dict(id))
        .and_then(|d| parse_ref_after(d, b"/Pages"))
    else {
        return Vec::new();
    };
    let target = page_number - 1;
    let mut found = None;
    for trust in [true, false] {
        let (mut rem, mut visited) = (target, [0u64; MAX_OBJECTS / 64]);
        found = find_nth_page(&mut doc, pages_id, &mut rem, 0, trust, None, &mut visited);
        if found.is_some() {
            break;
        }
    }
    let Some((page_dict, resources)) = found else {
        return Vec::new();
    };

    let (mut content_ids, mut content_len) = ([0u32; 64], 0usize);
    if let Some(single) = parse_ref_after(page_dict, b"/Contents") {
        content_ids[0] = single;
        content_len = 1;
    } else {
        for_each_ref_in_array(page_dict, b"/Contents", 64, |id| {
            content_ids[content_len] = id;
            content_len += 1;
            None::<()>
        });
    }
    if content_len == 0 {
        return Vec::new();
    }

    let cmap = build_page_cmap(&mut doc, resources);
    let mut out = String::with_capacity(256);
    for &id in &content_ids[..content_len] {
        let Some(body) = doc.obj_body(id) else {
            continue;
        };
        let Some(stream) = extract_uncompressed_stream(body) else {
            return Vec::new();
        };
        extract_from_content_stream(stream, &cmap, &mut out);
    }
    let trimmed = out.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CHUNK {
        Vec::new()
    } else {
        trimmed.as_bytes().to_vec()
    }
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

        let mut cmap = CMap::new();
        cmap.insert(0x01, '山');
        let mut out = "a".repeat(MAX_CHUNK - 1);
        decode_bytes(&[0x01], &cmap, &mut out);
        assert_eq!(out.len(), MAX_CHUNK - 1);

        let empty = CMap::new();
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
    fn preserves_filter_and_stream_words_in_text_exact_type_tokens_bfrange_and_tj_kerning() {
        let pdf = b"%PDF-1.7\n\
            1 0 obj << /Type /Catalog /PageLayout /SinglePage /Pages 2 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Kids [10 0 R 3 0 R] /Count 99 >> endobj\n\
            10 0 obj << /Type /PageLabels /Nums [0 << /S /D >>] >> endobj\n\
            3 0 obj << /Type /Page /Parent 2 0 R /Resources << /Font << /F1 6 0 R >> >> /Contents 4 0 R >> endobj\n\
            6 0 obj << /Type /Font /BaseFont /BitstreamVera /ToUnicode 7 0 R >> endobj\n\
            7 0 obj << /Name /BitstreamCMap >> stream\n1 beginbfrange\n<01> <03> <0041>\nendbfrange\nendstream endobj\n\
            4 0 obj << /Note /BitstreamDict >> stream\n\
            BT [(Check /Filter) -240 (upstream)] TJ (<010203>) ' ET\n\
            endstream endobj\n";
        assert_eq!(
            extract_page_text(pdf, 1),
            b"Check /Filter upstream\n<010203>"
        );

        let hex_mapped = b"%PDF-1.7\n\
            1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
            3 0 obj << /Type /Page /Resources << /Font << /F1 6 0 R >> >> /Contents 4 0 R >> endobj\n\
            6 0 obj << /Type /Font /ToUnicode 7 0 R >> endobj\n\
            7 0 obj << >> stream\n1 beginbfrange\n<01> <03> <0041>\nendbfrange\nendstream endobj\n\
            4 0 obj << >> stream\nBT <010203> ' ET\nendstream endobj\n";
        assert_eq!(extract_page_text(hex_mapped, 1), b"ABC");
    }

    #[test]
    #[ignore]
    fn bench_pdf_text() {
        use std::{hint::black_box as bb, time::Instant};
        for (pages, label) in [(80u32, "80p"), (500, "500p"), (2500, "2500p")] {
            let sample = fixture::sample(pages);
            let t = Instant::now();
            for i in 0..100u32 {
                let p = 2 + (i * 17) % (pages - 1);
                assert_eq!(
                    bb(extract_page_text(&sample, p)),
                    format!("Page {p}").into_bytes()
                );
            }
            println!("pdf_text_{label}_x100: {:?}", t.elapsed());
        }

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
