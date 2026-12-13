use super::{finite, identifier, single_line, text};
use iris_api::v2::ErrorCode;
use iris_api::{
    ButtonSpec, Color, FieldCondition, OverlayNode, SidebarSection, UiThemeSpec, Widget,
};
use std::collections::BTreeSet;

const MAX_THEME_ICONS: usize = 128;
const MAX_WIDGET_COUNT: usize = 512;
const MAX_WIDGET_DEPTH: usize = 4;
const MAX_SVG_BYTES: usize = 16 * 1024;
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

#[derive(Default)]
struct SvgRootDims<'a> {
    width: Option<&'a str>,
    height: Option<&'a str>,
    viewbox: Option<&'a str>,
}

fn validate_svg_tag_attrs<'a>(
    attrs: &'a str,
    is_root_svg: bool,
    seen: &mut Vec<&'a str>,
) -> Result<SvgRootDims<'a>, ErrorCode> {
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
            return Err(ErrorCode::InvalidArgument);
        }
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b':' | b'_' | b'-'))
        {
            i += 1;
        }
        let name = &attrs[name_start..i];
        if is_forbidden_svg_attr(name) || seen.iter().any(|prev| prev.eq_ignore_ascii_case(name)) {
            return Err(ErrorCode::InvalidArgument);
        }
        seen.push(name);
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            return Err(ErrorCode::InvalidArgument);
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || !matches!(bytes[i], b'"' | b'\'') {
            return Err(ErrorCode::InvalidArgument);
        }
        let quote = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            if bytes[i] == b'<' {
                return Err(ErrorCode::InvalidArgument);
            }
            i += 1;
        }
        if i >= bytes.len() {
            return Err(ErrorCode::InvalidArgument);
        }
        let value = &attrs[val_start..i];
        i += 1;
        if i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            return Err(ErrorCode::InvalidArgument);
        }
        if is_root_svg {
            match name {
                "width" => dims.width = Some(value),
                "height" => dims.height = Some(value),
                "viewBox" => dims.viewbox = Some(value),
                other
                    if other.eq_ignore_ascii_case("width")
                        || other.eq_ignore_ascii_case("height")
                        || other.eq_ignore_ascii_case("viewbox") =>
                {
                    return Err(ErrorCode::InvalidArgument);
                }
                _ => {}
            }
        }
    }
    Ok(dims)
}

fn scan_svg_number_prefix(raw: &str, allow_negative: bool) -> Result<(f64, &str), ErrorCode> {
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
        return Err(ErrorCode::InvalidArgument);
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
    let num: f64 = raw[..i].parse().map_err(|_| ErrorCode::InvalidArgument)?;
    if !num.is_finite() {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok((num, &raw[i..]))
}

fn parse_svg_length_px(raw: &str) -> Result<f64, ErrorCode> {
    let s = raw.trim_matches(|c: char| c.is_ascii_whitespace());
    if s.is_empty() {
        return Err(ErrorCode::InvalidArgument);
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
        return Err(ErrorCode::InvalidArgument);
    };
    let px = num * factor;
    if !px.is_finite() || !(MIN_SVG_DIMENSION_PX..=MAX_SVG_DIMENSION_PX).contains(&px) {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(px)
}

fn parse_svg_viewbox(raw: &str) -> Result<(f64, f64), ErrorCode> {
    let s = raw.trim_matches(|c: char| c.is_ascii_whitespace());
    if s.is_empty() {
        return Err(ErrorCode::InvalidArgument);
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut nums = [0.0_f64; 4];
    let mut count = 0usize;
    while i < bytes.len() {
        if count >= 4 {
            return Err(ErrorCode::InvalidArgument);
        }
        let token_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b',' {
            i += 1;
        }
        if i == token_start {
            return Err(ErrorCode::InvalidArgument);
        }
        let token = &s[token_start..i];
        let (val, rest) = scan_svg_number_prefix(token, true)?;
        if !rest.is_empty() {
            return Err(ErrorCode::InvalidArgument);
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
                return Err(ErrorCode::InvalidArgument);
            }
        }
    }
    if count != 4 {
        return Err(ErrorCode::InvalidArgument);
    }
    let [min_x, min_y, vb_w, vb_h] = nums;
    if min_x.abs() > MAX_SVG_VIEWBOX_COORD
        || min_y.abs() > MAX_SVG_VIEWBOX_COORD
        || !(MIN_SVG_DIMENSION_PX..=MAX_SVG_DIMENSION_PX).contains(&vb_w)
        || !(MIN_SVG_DIMENSION_PX..=MAX_SVG_DIMENSION_PX).contains(&vb_h)
        || vb_w / vb_h > MAX_SVG_ASPECT_RATIO
        || vb_h / vb_w > MAX_SVG_ASPECT_RATIO
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok((vb_w, vb_h))
}

fn validate_svg_element_dimensions(
    width: Option<&str>,
    height: Option<&str>,
    viewbox: Option<&str>,
) -> Result<(), ErrorCode> {
    let width = width.map(parse_svg_length_px).transpose()?;
    let height = height.map(parse_svg_length_px).transpose()?;
    let viewbox = viewbox.map(parse_svg_viewbox).transpose()?;
    // Require `viewBox` OR both explicit `width` and `height` so `usvg` never falls
    // back to `calculate_svg_bbox` over unbounded path geometry.
    let (resolved_w, resolved_h) = match (width, height, viewbox) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some((vb_w, vb_h))) => (w, w * (vb_h / vb_w)),
        (None, Some(h), Some((vb_w, vb_h))) => (h * (vb_w / vb_h), h),
        (None, None, Some((vb_w, vb_h))) => (vb_w, vb_h),
        _ => return Err(ErrorCode::InvalidArgument),
    };
    if !resolved_w.is_finite()
        || !resolved_h.is_finite()
        || !(MIN_SVG_DIMENSION_PX..=MAX_SVG_DIMENSION_PX).contains(&resolved_w)
        || !(MIN_SVG_DIMENSION_PX..=MAX_SVG_DIMENSION_PX).contains(&resolved_h)
        || resolved_w / resolved_h > MAX_SVG_ASPECT_RATIO
        || resolved_h / resolved_w > MAX_SVG_ASPECT_RATIO
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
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

/// Validates that an inline SVG icon uses strictly the safe static vector subset
/// (no scripts, external references, embedded styles, entities, event handlers, or foreignObject)
/// and caps intrinsic `<svg>` pixel dimensions to `1..=1024` pixels (aspect ratio `<= 64:1`).
pub(crate) fn validate_safe_svg(svg: &str) -> Result<(), ErrorCode> {
    let trimmed = svg.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SVG_BYTES {
        return Err(ErrorCode::InvalidArgument);
    }
    if trimmed.is_ascii() {
        if trimmed
            .bytes()
            .any(|b| (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r')) || b == 0x7f)
        {
            return Err(ErrorCode::InvalidArgument);
        }
    } else if trimmed
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    if !trimmed.starts_with("<svg") || !trimmed.ends_with("</svg>") {
        return Err(ErrorCode::InvalidArgument);
    }
    let bytes = trimmed.as_bytes();
    if has_forbidden_svg_token(bytes) {
        return Err(ErrorCode::InvalidArgument);
    }
    let mut i = 0usize;
    let mut tag_count = 0usize;
    let mut svg_depth = 0usize;
    let mut seen_attrs = Vec::with_capacity(8);
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == b'>') else {
                return Err(ErrorCode::InvalidArgument);
            };
            let inner = trimmed[i + 1..i + 1 + rel_end].trim();
            if inner.is_empty() || inner.contains('<') {
                return Err(ErrorCode::InvalidArgument);
            }
            let is_closing = inner.starts_with('/');
            let is_self_closing = !is_closing && inner.ends_with('/');
            if is_closing && inner.ends_with('/') {
                return Err(ErrorCode::InvalidArgument);
            }
            let body = if is_closing {
                &inner[1..]
            } else if is_self_closing {
                &inner[..inner.len() - 1]
            } else {
                inner
            }
            .trim();
            let tag_end = body
                .bytes()
                .position(|b| b.is_ascii_whitespace())
                .unwrap_or(body.len());
            let tag_name = &body[..tag_end];
            if !ALLOWED_SVG_TAGS.contains(&tag_name) {
                return Err(ErrorCode::InvalidArgument);
            }
            tag_count += 1;
            if tag_count > 128 {
                return Err(ErrorCode::QuotaExceeded);
            }
            if tag_count == 1 && (is_closing || is_self_closing || tag_name != "svg") {
                return Err(ErrorCode::InvalidArgument);
            }
            if tag_count > 1 && svg_depth == 0 {
                return Err(ErrorCode::InvalidArgument);
            }
            if is_closing {
                if tag_end < body.len() {
                    return Err(ErrorCode::InvalidArgument);
                }
                if tag_name == "svg" {
                    svg_depth = svg_depth.checked_sub(1).ok_or(ErrorCode::InvalidArgument)?;
                }
            } else {
                if tag_name == "svg" && tag_count > 1 {
                    return Err(ErrorCode::InvalidArgument);
                }
                let is_root_svg = tag_name == "svg";
                let dims = if tag_end < body.len() {
                    validate_svg_tag_attrs(&body[tag_end..], is_root_svg, &mut seen_attrs)?
                } else {
                    SvgRootDims::default()
                };
                if is_root_svg {
                    validate_svg_element_dimensions(dims.width, dims.height, dims.viewbox)?;
                    if !is_self_closing {
                        svg_depth += 1;
                    }
                }
            }
            i = i + 1 + rel_end + 1;
        } else {
            i += 1;
        }
    }
    if tag_count < 2 || svg_depth != 0 {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}

pub(crate) fn theme(value: &UiThemeSpec) -> Result<(), ErrorCode> {
    if let Some(name) = &value.name {
        text(name, 128)?;
    }
    for font in [&value.ui_font, &value.mono_font].into_iter().flatten() {
        single_line(font, 128)?;
    }
    for color in [
        &value.window_bg,
        &value.panel,
        &value.hover,
        &value.selected,
        &value.line,
        &value.line_strong,
        &value.text,
        &value.text_muted,
        &value.text_dim,
        &value.text_faint,
        &value.accent,
        &value.accent_text,
        &value.danger,
        &value.overlay,
        &value.scrim,
        &value.titlebar_bg,
        &value.dock_bg,
        &value.sidebar_bg,
        &value.card_bg,
        &value.timeline_track,
        &value.timeline_buffer,
        &value.timeline_fill,
        &value.timeline_ab,
        &value.timeline_marker,
    ]
    .into_iter()
    .flatten()
    {
        if !iris_api::is_valid_hex_color(color) {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    for metric in [
        value.titlebar_height,
        value.dock_height,
        value.row_height,
        value.corner_radius,
        value.corner_radius_md,
        value.corner_radius_sm,
    ]
    .into_iter()
    .flatten()
    {
        finite(metric.into(), 0., 512.)?;
    }
    if let Some(shell) = &value.shell {
        if let Some(max_w) = shell.floating_dock_max_width {
            finite(max_w.into(), 0., 4096.)?;
        }
        if let Some(margin) = shell.dock_margin {
            finite(margin.into(), 0., 128.)?;
        }
    }
    if value.icons.len() > MAX_THEME_ICONS {
        return Err(ErrorCode::QuotaExceeded);
    }
    for (icon_name, svg) in &value.icons {
        identifier(icon_name)?;
        validate_safe_svg(svg)?;
    }
    Ok(())
}

pub(super) fn validate_opt_color(color: Option<&Color>) -> Result<(), ErrorCode> {
    if let Some(Color::Hex(hex)) = color
        && !iris_api::is_valid_hex_color(hex)
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}

fn validate_field_condition(cond: Option<&FieldCondition>) -> Result<(), ErrorCode> {
    let Some(cond) = cond else {
        return Ok(());
    };
    identifier(&cond.field)?;
    if cond.equals_any.is_empty() {
        return Err(ErrorCode::InvalidArgument);
    }
    if cond.equals_any.len() > 32 {
        return Err(ErrorCode::QuotaExceeded);
    }
    for value in &cond.equals_any {
        text(value, 1024)?;
    }
    Ok(())
}

fn validate_button_spec(button: &ButtonSpec) -> Result<(), ErrorCode> {
    text(&button.label, 256)?;
    identifier(&button.action_id)?;
    if let Some(icon) = &button.icon {
        identifier(icon)?;
    }
    validate_opt_color(button.color.as_ref())?;
    if let Some(tooltip) = &button.tooltip {
        text(tooltip, 512)?;
    }
    Ok(())
}

pub(crate) fn widgets(values: &[Widget]) -> Result<(), ErrorCode> {
    let mut ids = BTreeSet::new();
    let mut count = 0usize;
    validate_widgets_recursive(values, 0, &mut ids, &mut count)
}

pub(crate) fn widgets_in_sections(sections: &[SidebarSection]) -> Result<(), ErrorCode> {
    let mut ids = BTreeSet::new();
    let mut count = 0usize;
    for section in sections {
        validate_widgets_recursive(&section.widgets, 0, &mut ids, &mut count)?;
    }
    Ok(())
}

fn validate_widgets_recursive<'a>(
    values: &'a [Widget],
    depth: usize,
    ids: &mut BTreeSet<&'a str>,
    count: &mut usize,
) -> Result<(), ErrorCode> {
    if depth > MAX_WIDGET_DEPTH {
        return Err(ErrorCode::InvalidArgument);
    }
    *count = count.saturating_add(values.len());
    if *count > MAX_WIDGET_COUNT {
        return Err(ErrorCode::QuotaExceeded);
    }
    for widget in values {
        // Validate every widget field directly without allocating intermediate JSON values.
        match widget {
            Widget::Label {
                text: label_text,
                muted: _,
                mono: _,
                color,
                size,
                bold: _,
                visible_when,
            } => {
                text(label_text, 4096)?;
                validate_opt_color(color.as_ref())?;
                if let Some(size) = size {
                    finite(f64::from(*size), 8., 64.)?;
                }
                validate_field_condition(visible_when.as_ref())?;
            }
            Widget::Stat {
                label,
                value,
                accent: _,
                color,
            } => {
                text(label, 4096)?;
                text(value, 4096)?;
                validate_opt_color(color.as_ref())?;
            }
            Widget::Progress {
                label,
                ratio,
                color,
                value_text,
                height,
            } => {
                text(label, 4096)?;
                validate_opt_color(color.as_ref())?;
                if let Some(value_text) = value_text {
                    text(value_text, 4096)?;
                }
                finite((*ratio).into(), 0., 1.)?;
                if let Some(height) = height {
                    finite(f64::from(*height), 2., 32.)?;
                }
            }
            Widget::Slider {
                id,
                label,
                value,
                min,
                max,
                step,
                unit,
                action_id,
            } => {
                identifier(id)?;
                if !ids.insert(id.as_str()) {
                    return Err(ErrorCode::InvalidArgument);
                }
                text(label, 4096)?;
                if let Some(unit) = unit {
                    text(unit, 4096)?;
                }
                finite(*min, -1e9, 1e9)?;
                finite(*max, *min, 1e9)?;
                finite(*value, *min, *max)?;
                finite(*step, f64::EPSILON, 1e9)?;
                identifier(action_id)?;
                if min == max {
                    return Err(ErrorCode::InvalidArgument);
                }
            }
            Widget::Button {
                label,
                action_id,
                icon,
                accent: _,
                color,
                disabled: _,
                tooltip,
            } => {
                text(label, 256)?;
                identifier(action_id)?;
                if let Some(icon) = icon {
                    identifier(icon)?;
                }
                validate_opt_color(color.as_ref())?;
                if let Some(tooltip) = tooltip {
                    text(tooltip, 512)?;
                }
            }
            Widget::ButtonGroup { buttons } => {
                *count = count.saturating_add(buttons.len());
                for button in buttons {
                    validate_button_spec(button)?;
                }
            }
            Widget::Input {
                id,
                label,
                value,
                placeholder,
                secret: _,
                action_id,
                visible_when,
            } => {
                identifier(id)?;
                if !ids.insert(id.as_str()) {
                    return Err(ErrorCode::InvalidArgument);
                }
                if let Some(label) = label {
                    text(label, 4096)?;
                }
                text(value, 4096)?;
                text(placeholder, 4096)?;
                if let Some(action_id) = action_id {
                    identifier(action_id)?;
                }
                validate_field_condition(visible_when.as_ref())?;
            }
            Widget::Toggle {
                id,
                label,
                checked: _,
                action_id,
                visible_when,
            } => {
                identifier(id)?;
                if !ids.insert(id.as_str()) {
                    return Err(ErrorCode::InvalidArgument);
                }
                text(label, 4096)?;
                if let Some(action_id) = action_id {
                    identifier(action_id)?;
                }
                validate_field_condition(visible_when.as_ref())?;
            }
            Widget::Select {
                id,
                label,
                selected,
                options,
                action_id,
                visible_when,
            } => {
                identifier(id)?;
                if !ids.insert(id.as_str()) {
                    return Err(ErrorCode::InvalidArgument);
                }
                if let Some(label) = label {
                    text(label, 4096)?;
                }
                text(selected, 4096)?;
                if let Some(action_id) = action_id {
                    identifier(action_id)?;
                }
                *count = count.saturating_add(options.len());
                let mut keys = BTreeSet::new();
                for option in options {
                    text(&option.label, 256)?;
                    text(&option.value, 1024)?;
                    if !keys.insert(option.value.as_str()) {
                        return Err(ErrorCode::InvalidArgument);
                    }
                }
                if !keys.contains(selected.as_str()) {
                    return Err(ErrorCode::InvalidArgument);
                }
                validate_field_condition(visible_when.as_ref())?;
            }
            Widget::ListItem {
                id,
                title,
                subtitle,
                badge,
                active: _,
                action_id,
                thumbnail,
                badge_color,
                secondary_action,
            } => {
                identifier(id)?;
                if !ids.insert(id.as_str()) {
                    return Err(ErrorCode::InvalidArgument);
                }
                text(title, 4096)?;
                if let Some(subtitle) = subtitle {
                    text(subtitle, 4096)?;
                }
                if let Some(badge) = badge {
                    text(badge, 4096)?;
                }
                validate_opt_color(badge_color.as_ref())?;
                identifier(action_id)?;
                if let Some(resource) = thumbnail {
                    super::remote(resource)?;
                }
                if let Some(secondary) = secondary_action {
                    *count = count.saturating_add(1);
                    validate_button_spec(secondary)?;
                }
            }
            Widget::PixelGrid {
                label,
                rows,
                copy_text,
                caption,
            } => {
                text(label, 4096)?;
                if let Some(copy_text) = copy_text {
                    text(copy_text, 4096)?;
                }
                if let Some(caption) = caption {
                    text(caption, 4096)?;
                }
                if rows.len() > 177 {
                    return Err(ErrorCode::InvalidArgument);
                }
                let expected_width = rows.first().map(String::len).unwrap_or(0);
                if expected_width > 177
                    || rows.iter().any(|row| {
                        row.len() != expected_width || !row.bytes().all(|b| b"01# ".contains(&b))
                    })
                {
                    return Err(ErrorCode::InvalidArgument);
                }
            }
            Widget::Link {
                label,
                url,
                button_text,
            } => {
                text(label, 4096)?;
                text(url, 4096)?;
                if let Some(button_text) = button_text {
                    text(button_text, 4096)?;
                }
                crate::url_resolver::normalize_url(url, crate::url_resolver::TransportKind::Http)?;
            }
            Widget::Row {
                children,
                gap,
                wrap: _,
                visible_when,
            }
            | Widget::Column {
                children,
                gap,
                visible_when,
            } => {
                if let Some(gap) = gap {
                    finite(f64::from(*gap), 0., 64.)?;
                }
                validate_field_condition(visible_when.as_ref())?;
                validate_widgets_recursive(children, depth + 1, ids, count)?;
            }
            Widget::Card {
                title,
                children,
                bg,
                border,
                accent: _,
                visible_when,
            } => {
                if let Some(title) = title {
                    text(title, 256)?;
                }
                validate_opt_color(bg.as_ref())?;
                validate_opt_color(border.as_ref())?;
                validate_field_condition(visible_when.as_ref())?;
                validate_widgets_recursive(children, depth + 1, ids, count)?;
            }
            Widget::Badge {
                text: badge_text,
                color,
                bg,
                icon,
                action_id,
            } => {
                single_line(badge_text, 128)?;
                validate_opt_color(color.as_ref())?;
                validate_opt_color(bg.as_ref())?;
                if let Some(icon) = icon {
                    identifier(icon)?;
                }
                if let Some(action_id) = action_id {
                    identifier(action_id)?;
                }
            }
            Widget::Image {
                remote,
                svg,
                width,
                height,
                aspect_ratio,
                radius,
                caption,
                action_id,
            } => {
                if remote.is_some() == svg.is_some() {
                    return Err(ErrorCode::InvalidArgument);
                }
                if let Some(resource) = remote {
                    super::remote(resource)?;
                }
                if let Some(svg_doc) = svg {
                    validate_safe_svg(svg_doc)?;
                }
                if let Some(w) = width {
                    finite(f64::from(*w), 8., 1024.)?;
                }
                if let Some(h) = height {
                    finite(f64::from(*h), 8., 1024.)?;
                }
                if let Some(aspect) = aspect_ratio {
                    numbers(&[*aspect], 0.1, 10.)?;
                }
                if let Some(radius) = radius {
                    finite(f64::from(*radius), 0., 64.)?;
                }
                if let Some(caption) = caption {
                    text(caption, 512)?;
                }
                if let Some(action_id) = action_id {
                    identifier(action_id)?;
                }
            }
            Widget::Divider => {}
        }
        if *count > MAX_WIDGET_COUNT {
            return Err(ErrorCode::QuotaExceeded);
        }
    }
    Ok(())
}
fn numbers(values: &[f32], min: f32, max: f32) -> Result<(), ErrorCode> {
    for value in values {
        if !value.is_finite() || !(min..=max).contains(value) {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    Ok(())
}
pub(crate) fn overlay(nodes: &[OverlayNode], interactive: bool) -> Result<(), ErrorCode> {
    overlay_with_limit(nodes, interactive, 2048)
}
pub(crate) fn overlay_with_limit(
    nodes: &[OverlayNode],
    interactive: bool,
    limit: usize,
) -> Result<(), ErrorCode> {
    if nodes.len() > 256 {
        return Err(ErrorCode::QuotaExceeded);
    }
    let mut elements = 0;
    for node in nodes {
        use OverlayNode::*;
        let cost = match node {
            Box {
                x,
                y,
                w,
                h,
                border_width,
                radius,
                opacity,
                ..
            } => {
                numbers(&[*x, *y, *w, *h, *opacity], 0., 1.)?;
                numbers(&[*border_width], 0., 16.)?;
                numbers(&[*radius], 0., 64.)?;
                1
            }
            Line {
                x1,
                y1,
                x2,
                y2,
                width,
                opacity,
                ..
            } => {
                numbers(&[*x1, *y1, *x2, *y2, *opacity], 0., 1.)?;
                numbers(&[*width], 0.5, 16.)?;
                1
            }
            Grid {
                cols,
                rows,
                opacity,
                ..
            } => {
                if !(1..=32).contains(cols) || !(1..=32).contains(rows) {
                    return Err(ErrorCode::InvalidArgument);
                }
                numbers(&[*opacity], 0., 1.)?;
                usize::from(cols + rows)
            }
            Crosshair {
                x,
                y,
                size,
                opacity,
                ..
            } => {
                numbers(&[*x, *y, *opacity], 0., 1.)?;
                numbers(&[*size], 0.005, 1.0)?;
                2
            }
            Text {
                x,
                y,
                text: value,
                size,
                opacity,
                bg_radius,
                padding,
                max_width,
                ..
            } => {
                numbers(&[*x, *y, *opacity], 0., 1.)?;
                numbers(&[*size], 8., 160.)?;
                if let Some(bg_radius) = bg_radius {
                    numbers(&[*bg_radius], 0., 64.)?;
                }
                if let Some(padding) = padding {
                    numbers(&[*padding], 0., 64.)?;
                }
                if let Some(max_width) = max_width {
                    numbers(&[*max_width], 0.01, 4096.)?;
                }
                text(value, 4096)?;
                4
            }
            Bars {
                x,
                y,
                w,
                h,
                values,
                opacity,
                gap,
                radius,
                ..
            } => {
                numbers(&[*x, *y, *w, *h, *opacity], 0., 1.)?;
                numbers(values, 0., 1.)?;
                if let Some(gap) = gap {
                    numbers(&[*gap], 0., 32.)?;
                }
                if let Some(radius) = radius {
                    numbers(&[*radius], 0., 32.)?;
                }
                if values.len() > 256 {
                    return Err(ErrorCode::QuotaExceeded);
                }
                values.len() + 1
            }
            Polyline {
                points,
                width,
                opacity,
                ..
            } => {
                if points.len() > 256 {
                    return Err(ErrorCode::QuotaExceeded);
                }
                for (px, py) in points {
                    numbers(&[*px, *py], 0., 1.)?;
                }
                numbers(&[*width], 0.5, 16.)?;
                numbers(&[*opacity], 0., 1.)?;
                points.len().max(1)
            }
            Circle {
                x,
                y,
                r,
                border_width,
                opacity,
                ..
            } => {
                numbers(&[*x, *y, *r, *opacity], 0., 1.)?;
                numbers(&[*border_width], 0., 16.)?;
                1
            }
            Button {
                id,
                x,
                y,
                label,
                icon,
                action_id,
                opacity,
                radius,
                tooltip,
                ..
            } => {
                if !interactive {
                    return Err(ErrorCode::Denied);
                }
                identifier(id)?;
                identifier(action_id)?;
                text(label, 256)?;
                numbers(&[*x, *y], 0., 1.)?;
                if let Some(icon) = icon {
                    identifier(icon)?;
                }
                if let Some(opacity) = opacity {
                    numbers(&[*opacity], 0., 1.)?;
                }
                if let Some(radius) = radius {
                    numbers(&[*radius], 0., 64.)?;
                }
                if let Some(tooltip) = tooltip {
                    text(tooltip, 512)?;
                }
                4
            }
        };
        elements += cost;
        if elements > limit {
            return Err(ErrorCode::QuotaExceeded);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{validate_safe_svg, widgets};
    use iris_api::{RemoteResource, Widget};

    #[test]
    fn list_item_thumbnail_validates_http_url_and_headers() {
        let valid_none = Widget::ListItem {
            id: "item-1".into(),
            title: "Episode 1".into(),
            subtitle: None,
            badge: None,
            active: false,
            action_id: "play".into(),
            thumbnail: None,
            badge_color: None,
            secondary_action: None,
        };
        assert!(widgets(&[valid_none]).is_ok());

        let valid_https = Widget::ListItem {
            id: "item-2".into(),
            title: "Episode 2".into(),
            subtitle: Some("Sub".into()),
            badge: Some("HD".into()),
            active: true,
            action_id: "play".into(),
            thumbnail: Some(RemoteResource {
                url: "https://cdn.example.com/poster.webp".into(),
                headers: vec![("Referer".into(), "https://example.com/".into())],
                origin_grant: None,
            }),
            badge_color: None,
            secondary_action: None,
        };
        assert!(widgets(&[valid_https]).is_ok());

        let bad_cases = [
            RemoteResource {
                url: "file:///etc/passwd".into(),
                headers: Vec::new(),
                origin_grant: None,
            },
            RemoteResource {
                url: "javascript:alert(1)".into(),
                headers: Vec::new(),
                origin_grant: None,
            },
            RemoteResource {
                url: "https://cdn.example.com/ok.jpg".into(),
                headers: vec![("X-Test".into(), "ok\r\nInjected: 1".into())],
                origin_grant: None,
            },
            RemoteResource {
                url: "https://cdn.example.com/ok.jpg".into(),
                headers: vec![("Host".into(), "evil.example".into())],
                origin_grant: None,
            },
        ];
        for bad in bad_cases {
            let item = Widget::ListItem {
                id: "bad-item".into(),
                title: "Bad".into(),
                subtitle: None,
                badge: None,
                active: false,
                action_id: "play".into(),
                thumbnail: Some(bad),
                badge_color: None,
                secondary_action: None,
            };
            assert!(widgets(&[item]).is_err());
        }
    }

    #[test]
    fn safe_svg_whitelist_accepts_clean_vector_and_rejects_active_content() {
        assert!(validate_safe_svg(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="currentColor"><path d="M4 3L13 8L4 13Z"/></svg>"#
        ).is_ok());

        for bad in [
            "<svg><script>alert(1)</script></svg>",
            "<svg><foreignObject><div>x</div></foreignObject></svg>",
            "<svg><image href=\"http://evil\"/></svg>",
            "<svg><use xlink:href=\"#x\"/></svg>",
            "<svg onclick=\"evil()\"><path d=\"M0 0\"/></svg>",
            "<svg><path style=\"fill:url(http://evil)\" d=\"M0 0\"/></svg>",
            "<!DOCTYPE svg><svg><path d=\"M0 0\"/></svg>",
            "<svg><style>body{}</style></svg>",
            "not an svg",
        ] {
            assert!(
                validate_safe_svg(bad).is_err(),
                "expected malicious SVG to be rejected: {bad}"
            );
        }
    }

    #[test]
    fn safe_svg_enforces_intrinsic_dimension_caps_and_rejects_adversarial_units() {
        for ok in [
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path d="M0 0"/></svg>"#,
            r#"<svg width="1024px" height="1024px"><rect x="0" y="0" width="10" height="10"/></svg>"#,
            r#"<svg width="10in" height="25cm" viewBox="-10, -10, 512, 512"><circle cx="8" cy="8" r="6"/></svg>"#,
            r#"<svg width="72pt" height="10pc"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 1024 1024"><path d="M0 0"/></svg>"#,
            r#"<svg width="512" viewBox="0 0 16 16"><path d="M0 0"/></svg>"#,
            r#"<svg height="512" viewBox="0 0 16 16"><path d="M0 0"/></svg>"#,
        ] {
            assert!(
                validate_safe_svg(ok).is_ok(),
                "expected bounded SVG to pass: {ok}"
            );
        }

        for bad in [
            // 4 GiB OOM reproducer from audit #225 P0
            r#"<svg width="32768" height="32768"><path d="M0 0"/></svg>"#,
            r#"<svg width="1025" height="16"><path d="M0 0"/></svg>"#,
            r#"<svg width="16" height="1025px"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 32768 32768"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 1025 100"><path d="M0 0"/></svg>"#,
            // Missing viewBox + missing width/height triggers usvg::calculate_svg_bbox 4 GiB OOM
            r#"<svg><path d="M0 0 L32768 32768"/></svg>"#,
            r#"<svg width="16"><path d="M0 0 L32768 32768"/></svg>"#,
            r#"<svg height="16"><path d="M0 0 L32768 32768"/></svg>"#,
            // Wrong XML case ignored by roxmltree/usvg -> calculate_svg_bbox 4 GiB OOM
            r#"<svg viewbox="0 0 16 16"><path d="M0 0 L32768 32768"/></svg>"#,
            r#"<svg WIDTH="16" HEIGHT="16"><path d="M0 0 L32768 32768"/></svg>"#,
            r#"<SVG width="16" height="16"><path d="M0 0"/></SVG>"#,
            r#"<svg width="16" WIDTH="32768" height="16"><path d="M0 0"/></svg>"#,
            // Sub-pixel / extreme aspect ratio OOM on gpui::svg() theme icons
            r#"<svg width="0.001" height="1000" viewBox="0 0 0.001 1000"><path d="M0 0"/></svg>"#,
            r#"<svg width="0.5" height="16" viewBox="0 0 16 16"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 0.5 16"><path d="M0 0"/></svg>"#,
            r#"<svg width="1" height="1024" viewBox="0 0 1 1024"><path d="M0 0"/></svg>"#,
            // Aspect-ratio explosion with single-axis width + viewBox
            r#"<svg width="1000" viewBox="0 0 1 10"><path d="M0 0"/></svg>"#,
            r#"<svg height="1000" viewBox="0 0 10 1"><path d="M0 0"/></svg>"#,
            // Oversized physical CSS units
            r#"<svg width="11in" height="16"><path d="M0 0"/></svg>"#,
            r#"<svg width="30cm" height="16"><path d="M0 0"/></svg>"#,
            r#"<svg width="300mm" height="16"><path d="M0 0"/></svg>"#,
            r#"<svg width="800pt" height="16"><path d="M0 0"/></svg>"#,
            r#"<svg width="65pc" height="16"><path d="M0 0"/></svg>"#,
            r#"<svg width="32768PX" height="16PX"><path d="M0 0"/></svg>"#,
            // Relative / ambiguous CSS units rejected
            r#"<svg width="100%" height="100%"><path d="M0 0"/></svg>"#,
            r#"<svg width="10em" height="10em"><path d="M0 0"/></svg>"#,
            r#"<svg width="10rem" height="10rem"><path d="M0 0"/></svg>"#,
            r#"<svg width="10vw" height="10vh"><path d="M0 0"/></svg>"#,
            // NaN / Infinity / zero / negative / scientific overflow
            r#"<svg width="NaN" height="16"><path d="M0 0"/></svg>"#,
            r#"<svg width="Infinity" height="16"><path d="M0 0"/></svg>"#,
            r#"<svg width="-16" height="16"><path d="M0 0"/></svg>"#,
            r#"<svg width="0" height="16"><path d="M0 0"/></svg>"#,
            r#"<svg width="1e5" height="16"><path d="M0 0"/></svg>"#,
            r#"<svg width="1E5" height="16"><path d="M0 0"/></svg>"#,
            r#"<svg width="1e309" height="16"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 NaN 16"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 -16 16"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 0 16"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 16"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 16 16 16"><path d="M0 0"/></svg>"#,
            // Entity smuggling, duplicate attributes, nested <svg>, multiple roots
            r#"<svg width="&#51;2768" height="&#51;2768"><path d="M0 0"/></svg>"#,
            r#"<svg width="16" width="32768" height="16"><path d="M0 0"/></svg>"#,
            r#"<svg viewBox="0 0 16 16"><svg width="16" height="16"><path d="M0 0"/></svg></svg>"#,
            r#"<svg viewBox="0 0 16 16"><svg width="32768" height="32768"><path d="M0 0"/></svg></svg>"#,
            r#"<svg width="16" height="16"><path d="M0 0"/></svg><svg width="16" height="16"><path d="M0 0"/></svg>"#,
        ] {
            assert!(
                validate_safe_svg(bad).is_err(),
                "expected oversized/malformed SVG to be rejected: {bad}"
            );
        }
    }

    #[test]
    fn recursive_widgets_enforce_depth_four_image_xor_and_expanded_overlay_bounds() {
        use super::{overlay, widgets};
        use iris_api::v2::ErrorCode;
        use iris_api::{Color, OverlayNode, TextAlign, Widget};

        let leaf = Widget::Badge {
            text: "4K".into(),
            color: Some(Color::White),
            bg: Some(Color::Accent),
            icon: None,
            action_id: None,
        };
        let wrap_row = |child: Widget| Widget::Row {
            children: vec![child],
            gap: Some(4.0),
            wrap: false,
            visible_when: None,
        };
        // 4 nested containers -> depth 4 leaf -> OK.
        let depth_four = wrap_row(wrap_row(wrap_row(wrap_row(leaf.clone()))));
        assert_eq!(widgets(&[depth_four]), Ok(()));
        // 5 nested containers -> depth 5 -> InvalidArgument.
        let depth_five = wrap_row(wrap_row(wrap_row(wrap_row(wrap_row(leaf)))));
        assert_eq!(widgets(&[depth_five]), Err(ErrorCode::InvalidArgument));

        // Widget::Image requires exactly one of `remote` or `svg`.
        let valid_svg_image = Widget::Image {
            remote: None,
            svg: Some(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6"/></svg>"#
                    .into(),
            ),
            width: Some(32.0),
            height: Some(32.0),
            aspect_ratio: None,
            radius: Some(4.0),
            caption: None,
            action_id: None,
        };
        assert_eq!(widgets(&[valid_svg_image]), Ok(()));
        let empty_image = Widget::Image {
            remote: None,
            svg: None,
            width: None,
            height: None,
            aspect_ratio: None,
            radius: None,
            caption: None,
            action_id: None,
        };
        assert_eq!(widgets(&[empty_image]), Err(ErrorCode::InvalidArgument));

        // Aligned overlay bounds: Box border_width <= 16, Line width 0.5..=16, Grid 1..=32,
        // Text size 8..=160, Crosshair arm 0.005..=1.0, Bars values <= 256.
        assert_eq!(
            overlay(
                &[
                    OverlayNode::Box {
                        x: 0.0,
                        y: 0.0,
                        w: 0.5,
                        h: 0.5,
                        fill: Some(Color::Dark),
                        border: Some(Color::White),
                        border_width: 16.0,
                        radius: 64.0,
                        opacity: 1.0,
                    },
                    OverlayNode::Line {
                        x1: 0.0,
                        y1: 0.5,
                        x2: 1.0,
                        y2: 0.5,
                        color: Color::White,
                        width: 0.5,
                        opacity: 0.8,
                    },
                    OverlayNode::Grid {
                        cols: 1,
                        rows: 32,
                        color: Color::White,
                        opacity: 0.4,
                    },
                    OverlayNode::Crosshair {
                        x: 0.5,
                        y: 0.5,
                        size: 0.005,
                        color: Color::Accent,
                        opacity: 1.0,
                    },
                    OverlayNode::Text {
                        x: 0.5,
                        y: 0.5,
                        text: "Big".into(),
                        size: 160.0,
                        color: Color::White,
                        bg: None,
                        mono: false,
                        align: TextAlign::Center,
                        opacity: 1.0,
                        bold: true,
                        border: None,
                        bg_radius: Some(8.0),
                        padding: Some(6.0),
                        max_width: Some(320.0),
                    },
                    OverlayNode::Bars {
                        x: 0.1,
                        y: 0.8,
                        w: 0.8,
                        h: 0.1,
                        values: vec![0.5; 256],
                        color: Color::Accent,
                        opacity: 0.8,
                        gap: Some(1.0),
                        radius: Some(2.0),
                        bg: None,
                    },
                ],
                true,
            ),
            Ok(())
        );
        assert_eq!(
            overlay(
                &[OverlayNode::Line {
                    x1: 0.0,
                    y1: 0.0,
                    x2: 1.0,
                    y2: 1.0,
                    color: Color::White,
                    width: 0.25,
                    opacity: 1.0,
                }],
                true,
            ),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(
            overlay(
                &[OverlayNode::Box {
                    x: 0.0,
                    y: 0.0,
                    w: 0.2,
                    h: 0.2,
                    fill: None,
                    border: None,
                    border_width: 17.0,
                    radius: 0.0,
                    opacity: 1.0,
                }],
                true,
            ),
            Err(ErrorCode::InvalidArgument)
        );
    }
}
