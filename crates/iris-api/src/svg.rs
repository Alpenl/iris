//! Safe static SVG vector subset validation shared across host, SDK, and CLI validators.
//!
//! Pure `std`-only implementation (zero extra dependencies) matching the host's
//! strict static SVG subset: whitelisted tags only, no scripts, external references,
//! embedded styles, entities, event handlers, or nested `<svg>`, and bounded intrinsic
//! pixel dimensions (`1..=1024px`, aspect ratio `<= 64:1`).

pub const MAX_SVG_BYTES: usize = 16 * 1024;
const MAX_SVG_TAGS: usize = 128;
const MIN_SVG_DIMENSION_PX: f64 = 1.0;
const MAX_SVG_DIMENSION_PX: f64 = 1024.0;
const MAX_SVG_ASPECT_RATIO: f64 = 64.0;
const MAX_SVG_VIEWBOX_COORD: f64 = 1_000_000.0;
const ALLOWED_SVG_TAGS: &[&str] = &[
    "svg", "g", "path", "circle", "ellipse", "rect", "line", "polyline", "polygon",
];

fn is_forbidden_svg_attr(attr: &str) -> bool {
    let bytes = attr.as_bytes();
    (bytes.len() >= 2 && bytes[..2].eq_ignore_ascii_case(b"on"))
        || (bytes.len() >= 5 && bytes[bytes.len() - 5..].eq_ignore_ascii_case(b":href"))
        || attr.eq_ignore_ascii_case("href")
        || attr.eq_ignore_ascii_case("style")
        || attr.eq_ignore_ascii_case("filter")
        || attr.eq_ignore_ascii_case("clip-path")
        || attr.eq_ignore_ascii_case("mask")
        || attr.eq_ignore_ascii_case("src")
}

/// Validated static SVG metadata and root `<svg>` attribute byte spans
/// (all byte offsets are relative to `svg.trim()`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParsedSafeSvg {
    /// Byte index of the closing `>` of the root `<svg ...>` opening tag in `svg.trim()`.
    pub root_open_tag_end: usize,
    /// Explicit root `width` attribute converted to CSS pixels (`1..=1024`), if declared.
    pub width_px: Option<f64>,
    /// Explicit root `height` attribute converted to CSS pixels (`1..=1024`), if declared.
    pub height_px: Option<f64>,
    /// Parsed root `viewBox` `(min_x, min_y, width, height)`, if declared.
    pub view_box: Option<(f64, f64, f64, f64)>,
    /// Resolved intrinsic `(width, height)` in CSS pixels (`1..=1024`, aspect ratio `<= 64:1`),
    /// using exact `viewBox` aspect-ratio scaling when only `width` or `height` is set.
    pub intrinsic_size: (f64, f64),
    /// Byte range `(start, end)` of the root `width="..."` attribute in `svg.trim()`, if present.
    pub width_attr_span: Option<(usize, usize)>,
    /// Byte range `(start, end)` of the root `height="..."` attribute in `svg.trim()`, if present.
    pub height_attr_span: Option<(usize, usize)>,
    /// Byte range `(start, end)` of the root `viewBox="..."` attribute in `svg.trim()`, if present.
    pub view_box_attr_span: Option<(usize, usize)>,
}

#[derive(Default)]
struct SvgRootDims<'a> {
    width: Option<(&'a str, (usize, usize))>,
    height: Option<(&'a str, (usize, usize))>,
    viewbox: Option<(&'a str, (usize, usize))>,
}

fn validate_svg_tag_attrs<'a>(
    attrs: &'a str,
    attrs_base_offset: usize,
    is_root_svg: bool,
    seen: &mut Vec<&'a str>,
) -> Result<SvgRootDims<'a>, &'static str> {
    let bytes = attrs.as_bytes();
    let mut i = 0usize;
    let mut dims = SvgRootDims::default();
    seen.clear();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        if !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
            return Err("malformed SVG attribute name");
        }
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b':' | b'_' | b'-'))
        {
            i += 1;
        }
        let name = &attrs[name_start..i];
        if is_forbidden_svg_attr(name) {
            return Err("forbidden SVG attribute");
        }
        if seen.iter().any(|prev| prev.eq_ignore_ascii_case(name)) {
            return Err("duplicate SVG attribute");
        }
        seen.push(name);
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            return Err("malformed SVG attribute");
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || !matches!(bytes[i], b'"' | b'\'') {
            return Err("SVG attribute values must be quoted");
        }
        let quote = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            if bytes[i] == b'<' {
                return Err("SVG attribute value must not contain `<`");
            }
            i += 1;
        }
        if i >= bytes.len() {
            return Err("unterminated SVG attribute value");
        }
        let value = &attrs[val_start..i];
        i += 1;
        let attr_span = (attrs_base_offset + name_start, attrs_base_offset + i);
        if i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            return Err("missing whitespace between SVG attributes");
        }
        if is_root_svg {
            match name {
                "width" => dims.width = Some((value, attr_span)),
                "height" => dims.height = Some((value, attr_span)),
                "viewBox" => dims.viewbox = Some((value, attr_span)),
                other
                    if other.eq_ignore_ascii_case("width")
                        || other.eq_ignore_ascii_case("height")
                        || other.eq_ignore_ascii_case("viewbox") =>
                {
                    return Err("root <svg> dimension attributes are case-sensitive");
                }
                _ => {}
            }
        }
    }
    Ok(dims)
}

fn scan_svg_number_prefix(raw: &str, allow_negative: bool) -> Result<(f64, &str), &'static str> {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    if i < bytes.len() && (bytes[i] == b'+' || (allow_negative && bytes[i] == b'-')) {
        i += 1;
    }
    let mut has_digits = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        has_digits = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digits = true;
            i += 1;
        }
    }
    if !has_digits {
        return Err("invalid SVG number");
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        let mut exp_i = i + 1;
        if exp_i < bytes.len() && matches!(bytes[exp_i], b'+' | b'-') {
            exp_i += 1;
        }
        let exp_digits_start = exp_i;
        while exp_i < bytes.len() && bytes[exp_i].is_ascii_digit() {
            exp_i += 1;
        }
        if exp_i > exp_digits_start {
            i = exp_i;
        }
    }
    let num: f64 = raw[..i].parse().map_err(|_| "invalid SVG number")?;
    if !num.is_finite() {
        return Err("non-finite SVG number");
    }
    Ok((num, &raw[i..]))
}

fn parse_svg_length_px(raw: &str) -> Result<f64, &'static str> {
    let s = raw.trim_matches(|c: char| c.is_ascii_whitespace());
    if s.is_empty() {
        return Err("empty SVG dimension");
    }
    let (num, unit) = scan_svg_number_prefix(s, false)?;
    let factor = if unit.is_empty() || unit.eq_ignore_ascii_case("px") {
        1.0
    } else if unit.eq_ignore_ascii_case("pt") {
        96.0 / 72.0
    } else if unit.eq_ignore_ascii_case("pc") {
        16.0
    } else if unit.eq_ignore_ascii_case("in") {
        96.0
    } else if unit.eq_ignore_ascii_case("cm") {
        96.0 / 2.54
    } else if unit.eq_ignore_ascii_case("mm") {
        96.0 / 25.4
    } else if unit.eq_ignore_ascii_case("q") {
        96.0 / 101.6
    } else {
        return Err("unsupported SVG dimension unit");
    };
    let px = num * factor;
    if !px.is_finite() || !(MIN_SVG_DIMENSION_PX..=MAX_SVG_DIMENSION_PX).contains(&px) {
        return Err("SVG width/height must be in 1..=1024 px");
    }
    Ok(px)
}

fn parse_svg_viewbox(raw: &str) -> Result<(f64, f64, f64, f64), &'static str> {
    let s = raw.trim_matches(|c: char| c.is_ascii_whitespace());
    if s.is_empty() {
        return Err("empty SVG viewBox");
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut nums = [0.0_f64; 4];
    let mut count = 0usize;
    while i < bytes.len() {
        if count >= 4 {
            return Err("SVG viewBox must have exactly 4 numbers");
        }
        let token_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b',' {
            i += 1;
        }
        if i == token_start {
            return Err("invalid SVG viewBox separator");
        }
        let token = &s[token_start..i];
        let (val, rest) = scan_svg_number_prefix(token, true)?;
        if !rest.is_empty() {
            return Err("invalid SVG viewBox number");
        }
        nums[count] = val;
        count += 1;

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                return Err("trailing comma in SVG viewBox");
            }
        }
    }
    if count != 4 {
        return Err("SVG viewBox must have exactly 4 numbers");
    }
    let [min_x, min_y, vb_w, vb_h] = nums;
    if min_x.abs() > MAX_SVG_VIEWBOX_COORD
        || min_y.abs() > MAX_SVG_VIEWBOX_COORD
        || !(MIN_SVG_DIMENSION_PX..=MAX_SVG_DIMENSION_PX).contains(&vb_w)
        || !(MIN_SVG_DIMENSION_PX..=MAX_SVG_DIMENSION_PX).contains(&vb_h)
        || vb_w / vb_h > MAX_SVG_ASPECT_RATIO
        || vb_h / vb_w > MAX_SVG_ASPECT_RATIO
    {
        return Err(
            "SVG viewBox coordinates, size (1..=1024), or aspect ratio (<= 64:1) out of bounds",
        );
    }
    Ok((min_x, min_y, vb_w, vb_h))
}

fn resolve_svg_root_metadata(
    root_open_tag_end: usize,
    dims: &SvgRootDims<'_>,
) -> Result<ParsedSafeSvg, &'static str> {
    let width_px = dims
        .width
        .map(|(v, _)| parse_svg_length_px(v))
        .transpose()?;
    let height_px = dims
        .height
        .map(|(v, _)| parse_svg_length_px(v))
        .transpose()?;
    let view_box = dims
        .viewbox
        .map(|(v, _)| parse_svg_viewbox(v))
        .transpose()?;
    // Require `viewBox` OR both explicit `width` and `height` so `usvg` never falls
    // back to `calculate_svg_bbox` over unbounded path geometry.
    let (resolved_w, resolved_h) = match (width_px, height_px, view_box) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some((_, _, vb_w, vb_h))) => (w, w * (vb_h / vb_w)),
        (None, Some(h), Some((_, _, vb_w, vb_h))) => (h * (vb_w / vb_h), h),
        (None, None, Some((_, _, vb_w, vb_h))) => (vb_w, vb_h),
        _ => return Err("root <svg> must declare viewBox or both width and height"),
    };
    if !resolved_w.is_finite()
        || !resolved_h.is_finite()
        || !(MIN_SVG_DIMENSION_PX..=MAX_SVG_DIMENSION_PX).contains(&resolved_w)
        || !(MIN_SVG_DIMENSION_PX..=MAX_SVG_DIMENSION_PX).contains(&resolved_h)
        || resolved_w / resolved_h > MAX_SVG_ASPECT_RATIO
        || resolved_h / resolved_w > MAX_SVG_ASPECT_RATIO
    {
        return Err(
            "resolved SVG dimensions (1..=1024 px) or aspect ratio (<= 64:1) out of bounds",
        );
    }
    Ok(ParsedSafeSvg {
        root_open_tag_end,
        width_px,
        height_px,
        view_box,
        intrinsic_size: (resolved_w, resolved_h),
        width_attr_span: dims.width.map(|(_, span)| span),
        height_attr_span: dims.height.map(|(_, span)| span),
        view_box_attr_span: dims.viewbox.map(|(_, span)| span),
    })
}

fn has_forbidden_svg_token(bytes: &[u8]) -> bool {
    let starts_ci = |slice: &[u8], pat: &[u8]| {
        slice.len() >= pat.len() && slice[..pat.len()].eq_ignore_ascii_case(pat)
    };
    for (idx, &b) in bytes.iter().enumerate() {
        let rest = &bytes[idx..];
        let matched = match b {
            b'<' => rest.len() >= 2 && matches!(rest[1], b'!' | b'?'),
            b'&' => rest.len() >= 2 && rest[1] == b'#',
            b'j' | b'J' => starts_ci(rest, b"javascript:"),
            b'v' | b'V' => starts_ci(rest, b"vbscript:"),
            b'd' | b'D' => starts_ci(rest, b"data:"),
            b'u' | b'U' => starts_ci(rest, b"url("),
            b'@' => starts_ci(rest, b"@import"),
            b'x' | b'X' => starts_ci(rest, b"xlink:href") || starts_ci(rest, b"xmlns:xlink"),
            _ => false,
        };
        if matched {
            return true;
        }
    }
    false
}

/// Validates and parses an SVG document (UTF-8 bytes) against the canonical safe static vector
/// subset (no scripts, external references, embedded styles, entities, event handlers, or nested
/// `<svg>`) with bounded trimmed size (`<= 16 KiB`), tag count (`<= 128`), and intrinsic pixel
/// dimensions (`1..=1024`, aspect ratio `<= 64:1`).
pub fn parse_safe_svg(bytes: &[u8]) -> Result<ParsedSafeSvg, &'static str> {
    let svg = std::str::from_utf8(bytes).map_err(|_| "SVG is not valid UTF-8")?;
    parse_safe_svg_str(svg)
}

/// String-slice counterpart of [`parse_safe_svg`], returning root `<svg>` dimensions and byte
/// spans relative to `svg.trim()`.
pub fn parse_safe_svg_str(svg: &str) -> Result<ParsedSafeSvg, &'static str> {
    let trimmed = svg.trim();
    if trimmed.is_empty() {
        return Err("SVG document is empty");
    }
    if trimmed.len() > MAX_SVG_BYTES {
        return Err("SVG exceeds 16384 bytes");
    }
    if trimmed.is_ascii() {
        if trimmed
            .bytes()
            .any(|b| (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r')) || b == 0x7f)
        {
            return Err("SVG contains disallowed control characters");
        }
    } else if trimmed
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err("SVG contains disallowed control characters");
    }
    if !trimmed.starts_with("<svg") || !trimmed.ends_with("</svg>") {
        return Err("document must be a single root <svg> element");
    }
    let bytes = trimmed.as_bytes();
    if has_forbidden_svg_token(bytes) {
        return Err("SVG contains forbidden token");
    }
    let mut i = 0usize;
    let mut tag_count = 0usize;
    let mut svg_depth = 0usize;
    let mut parsed_root: Option<ParsedSafeSvg> = None;
    let mut seen_attrs = Vec::with_capacity(8);
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == b'>') else {
                return Err("unterminated SVG tag");
            };
            let gt_idx = i + 1 + rel_end;
            let raw_inner = &trimmed[i + 1..gt_idx];
            let inner_lead = raw_inner.len() - raw_inner.trim_start().len();
            let inner = raw_inner.trim();
            if inner.is_empty() || inner.contains('<') {
                return Err("malformed SVG tag");
            }
            let inner_abs_start = i + 1 + inner_lead;
            let is_closing = inner.starts_with('/');
            let is_self_closing = !is_closing && inner.ends_with('/');
            if is_closing && inner.ends_with('/') {
                return Err("malformed closing SVG tag");
            }
            let (raw_body, raw_body_start) = if is_closing {
                (&inner[1..], inner_abs_start + 1)
            } else if is_self_closing {
                (&inner[..inner.len() - 1], inner_abs_start)
            } else {
                (inner, inner_abs_start)
            };
            let body_lead = raw_body.len() - raw_body.trim_start().len();
            let body = raw_body.trim();
            let body_abs_start = raw_body_start + body_lead;
            let tag_end = body
                .bytes()
                .position(|b| b.is_ascii_whitespace())
                .unwrap_or(body.len());
            let tag_name = &body[..tag_end];
            if !ALLOWED_SVG_TAGS.contains(&tag_name) {
                return Err("disallowed SVG element");
            }
            tag_count += 1;
            if tag_count > MAX_SVG_TAGS {
                return Err("SVG exceeds 128 tags");
            }
            if tag_count == 1 && (is_closing || is_self_closing || tag_name != "svg") {
                return Err("SVG must start with an opening <svg> root element");
            }
            if tag_count > 1 && svg_depth == 0 {
                return Err("trailing SVG content after root </svg>");
            }
            if is_closing {
                if tag_end < body.len() {
                    return Err("closing SVG tag must not contain attributes");
                }
                if tag_name == "svg" {
                    svg_depth = svg_depth
                        .checked_sub(1)
                        .ok_or("unbalanced </svg> closing tag")?;
                }
            } else {
                if tag_name == "svg" && tag_count > 1 {
                    return Err("nested <svg> element is forbidden");
                }
                let is_root_svg = tag_name == "svg";
                let dims = if tag_end < body.len() {
                    validate_svg_tag_attrs(
                        &body[tag_end..],
                        body_abs_start + tag_end,
                        is_root_svg,
                        &mut seen_attrs,
                    )?
                } else {
                    SvgRootDims::default()
                };
                if is_root_svg {
                    parsed_root = Some(resolve_svg_root_metadata(gt_idx, &dims)?);
                    if !is_self_closing {
                        svg_depth += 1;
                    }
                }
            }
            i = gt_idx + 1;
        } else {
            i += 1;
        }
    }
    if tag_count < 2 || svg_depth != 0 {
        return Err("SVG must contain balanced root <svg> tags");
    }
    parsed_root.ok_or("SVG must contain balanced root <svg> tags")
}

/// Validates that an SVG document (UTF-8 bytes) uses strictly the safe static vector subset
/// (no scripts, external references, embedded styles, entities, event handlers, or nested `<svg>`)
/// and caps trimmed size to `16 KiB`, tag count to `128`, and intrinsic `<svg>` pixel dimensions
/// to `1..=1024` pixels (aspect ratio `<= 64:1`).
pub fn validate_safe_svg(bytes: &[u8]) -> Result<(), &'static str> {
    parse_safe_svg(bytes).map(|_| ())
}

/// String-slice counterpart of [`validate_safe_svg`].
pub fn validate_safe_svg_str(svg: &str) -> Result<(), &'static str> {
    parse_safe_svg_str(svg).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_SVG_BYTES, ParsedSafeSvg, parse_safe_svg, parse_safe_svg_str, validate_safe_svg,
        validate_safe_svg_str,
    };

    #[test]
    fn accepts_valid_static_svg_and_exact_trimmed_byte_limit() {
        let ok = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path d="M0 0h24v24H0z"/></svg>"#;
        assert!(validate_safe_svg(ok.as_bytes()).is_ok());

        // Exact 16,384 bytes trimmed + trailing newline MUST pass (host parity).
        let prefix = r#"<svg viewBox="0 0 24 24"><path d=""#;
        let suffix = r#""/></svg>"#;
        let fill_len = MAX_SVG_BYTES - prefix.len() - suffix.len();
        let exact = format!("{prefix}{}{suffix}\n", "M".repeat(fill_len));
        assert_eq!(exact.len(), MAX_SVG_BYTES + 1);
        assert_eq!(exact.trim().len(), MAX_SVG_BYTES);
        assert!(validate_safe_svg(exact.as_bytes()).is_ok());

        // 16,385 bytes trimmed MUST fail.
        let too_big = format!("{prefix}{}{suffix}", "M".repeat(fill_len + 1));
        assert!(validate_safe_svg(too_big.as_bytes()).is_err());
    }

    #[test]
    fn rejects_unsafe_and_oversized_svgs_matching_host() {
        let bad_cases = [
            // Oversized dimensions / percentage units
            r#"<svg width="2048" height="2048"><rect x="0" y="0" width="10" height="10"/></svg>"#,
            r#"<svg width="100%" height="100%"><rect x="0" y="0" width="10" height="10"/></svg>"#,
            r#"<svg width="100" height="1" viewBox="0 0 100 1"><path d="M0 0"/></svg>"#,
            // ViewBox aspect > 64:1, min_x > 1e6, bad count
            r#"<svg viewBox="0 0 100 1"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="2000000 0 24 24"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 24 24,"><path d="M0 0"/></svg>"#,
            // Nested <svg>
            r#"<svg viewBox="0 0 24 24"><svg viewBox="0 0 12 12"><path d="M0 0"/></svg></svg>"#,
            // Case-mismatched dimension attrs
            r#"<svg viewbox="0 0 24 24"><path d="M0 0"/></svg>"#,
            r#"<svg WIDTH="24" height="24"><path d="M0 0"/></svg>"#,
            // Closing tag with attributes
            r#"<svg viewBox="0 0 24 24"><path d="M0 0"></path foo="bar"></svg>"#,
            // '<' inside attribute value
            r#"<svg viewBox="0 0 24 24"><path d="M0<0"/></svg>"#,
            // Forbidden attributes & tokens
            r#"<svg viewBox="0 0 24 24" onclick="alert(1)"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 24 24"><path style="fill:red" d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 24 24"><path filter="url(#f)" d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 24 24"><path clip-path="x" d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 24 24"><path mask="x" d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 24 24"><path href="https://evil" d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 24 24"><path src="x" d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 24 24"><!-- comment --><path d="M0 0"/></svg>"#,
            r#"<?xml version="1.0"?><svg viewBox="0 0 24 24"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 24 24"><path d="&#65;"/></svg>"#,
            r#"<svg viewBox="0 0 24 24"><path fill="url(#g)" d="M0 0"/></svg>"#,
            // Disallowed tag
            r#"<svg viewBox="0 0 24 24"><script>x()</script></svg>"#,
            r#"<svg viewBox="0 0 24 24"><foreignObject/></svg>"#,
            // Missing dimensions
            r#"<svg><path d="M0 0"/></svg>"#,
            r#"<svg width="24"><path d="M0 0"/></svg>"#,
            // Trailing content after root </svg>
            r#"<svg viewBox="0 0 24 24"><path d="M0 0"/></svg><svg viewBox="0 0 24 24"></svg>"#,
        ];
        for case in bad_cases {
            assert!(
                validate_safe_svg_str(case).is_err(),
                "expected rejection for SVG: {case}"
            );
        }

        // > 128 tags rejected
        let many_paths = "<path d=\"M0 0\"/>".repeat(127);
        let too_many = format!(r#"<svg viewBox="0 0 24 24">{many_paths}</svg>"#);
        assert!(validate_safe_svg_str(&too_many).is_err());

        // Non-UTF-8 rejected
        assert!(validate_safe_svg(&[0xff, 0xfe]).is_err());
    }

    #[test]
    fn parse_safe_svg_computes_exact_viewbox_scaling_units_and_root_spans() {
        // Width-only + viewBox scales height proportionally by viewBox aspect ratio.
        let width_vb = r#"  <svg xmlns="http://www.w3.org/2000/svg" width="200" viewBox="0 0 100 50"><path d="M0 0"/></svg>  "#;
        let trimmed = width_vb.trim();
        let parsed: ParsedSafeSvg = parse_safe_svg_str(width_vb).expect("valid width+viewBox");
        assert_eq!(parsed.width_px, Some(200.0));
        assert_eq!(parsed.height_px, None);
        assert_eq!(parsed.view_box, Some((0.0, 0.0, 100.0, 50.0)));
        assert_eq!(parsed.intrinsic_size, (200.0, 100.0));
        assert_eq!(trimmed.as_bytes()[parsed.root_open_tag_end], b'>');
        let w_span = parsed.width_attr_span.expect("width span");
        assert_eq!(&trimmed[w_span.0..w_span.1], r#"width="200""#);
        assert_eq!(parsed.height_attr_span, None);
        let vb_span = parsed.view_box_attr_span.expect("viewBox span");
        assert_eq!(&trimmed[vb_span.0..vb_span.1], r#"viewBox="0 0 100 50""#);

        // Height-only + viewBox scales width proportionally by viewBox aspect ratio.
        let height_vb = r#"<svg height="100" viewBox="-10 -5 200 50"><rect/></svg>"#;
        let parsed = parse_safe_svg(height_vb.as_bytes()).expect("valid height+viewBox");
        assert_eq!(parsed.width_px, None);
        assert_eq!(parsed.height_px, Some(100.0));
        assert_eq!(parsed.view_box, Some((-10.0, -5.0, 200.0, 50.0)));
        assert_eq!(parsed.intrinsic_size, (400.0, 100.0));
        assert_eq!(parsed.width_attr_span, None);
        let h_span = parsed.height_attr_span.expect("height span");
        assert_eq!(&height_vb[h_span.0..h_span.1], r#"height="100""#);

        // Absolute CSS units (in, pt, pc, cm, mm, q) convert accurately within 1..=1024 px.
        let inches = r#"<svg width="2in" height="72pt"><rect width="192" height="96"/></svg>"#;
        let parsed = parse_safe_svg_str(inches).expect("valid in/pt units");
        assert!((parsed.intrinsic_size.0 - 192.0).abs() < 1e-6);
        assert!((parsed.intrinsic_size.1 - 96.0).abs() < 1e-6);
        assert_eq!(parsed.view_box, None);
        assert_eq!(parsed.view_box_attr_span, None);
        let w_span = parsed.width_attr_span.unwrap();
        let h_span = parsed.height_attr_span.unwrap();
        assert_eq!(&inches[w_span.0..w_span.1], r#"width="2in""#);
        assert_eq!(&inches[h_span.0..h_span.1], r#"height="72pt""#);

        // 10in = 960px (<= 1024) accepted; 11in = 1056px (> 1024) rejected.
        assert!(
            parse_safe_svg_str(r#"<svg width="10in" height="10in"><path d="M0 0"/></svg>"#).is_ok()
        );
        assert!(
            parse_safe_svg_str(r#"<svg width="11in" height="10in"><path d="M0 0"/></svg>"#)
                .is_err()
        );

        // Splicing out width/height spans and appending normalized attrs yields valid SVG.
        let src = r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><rect width="200" height="100"/></svg>"#;
        let p = parse_safe_svg_str(src).unwrap();
        let mut spans = [p.width_attr_span, p.height_attr_span]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        spans.sort_unstable_by_key(|&(s, _)| s);
        let mut rewritten = String::new();
        let mut cursor = 0;
        for (s, e) in spans {
            rewritten.push_str(&src[cursor..s]);
            cursor = e;
        }
        rewritten.push_str(&src[cursor..p.root_open_tag_end]);
        rewritten.push_str(r#" width="640" height="320" viewBox="0 0 200 100""#);
        rewritten.push_str(&src[p.root_open_tag_end..]);
        let reparsed = parse_safe_svg_str(&rewritten).expect("rewritten svg remains valid");
        assert_eq!(reparsed.intrinsic_size, (640.0, 320.0));
        assert_eq!(reparsed.view_box, Some((0.0, 0.0, 200.0, 100.0)));
    }
}
