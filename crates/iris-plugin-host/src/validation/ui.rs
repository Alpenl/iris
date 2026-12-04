use super::{finite, identifier, single_line, text};
use iris_api::v2::ErrorCode;
use iris_api::{BarSpec, LayoutItem, OverlayNode, ShellLayoutSpec, UiThemeSpec, Widget};
use std::collections::BTreeSet;

const MAX_THEME_ICONS: usize = 64;
const MAX_SVG_BYTES: usize = 16 * 1024;
const ALLOWED_SVG_TAGS: &[&str] = &[
    "svg", "g", "path", "circle", "ellipse", "rect", "line", "polyline", "polygon",
];

/// Validates that an inline SVG icon uses strictly the safe static vector subset
/// (no scripts, external references, embedded styles, entities, event handlers, or foreignObject).
pub(crate) fn validate_safe_svg(svg: &str) -> Result<(), ErrorCode> {
    let trimmed = svg.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SVG_BYTES {
        return Err(ErrorCode::InvalidArgument);
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("<svg") || !lower.ends_with("</svg>") {
        return Err(ErrorCode::InvalidArgument);
    }
    for forbidden in [
        "<!",
        "<?",
        "javascript:",
        "vbscript:",
        "data:",
        "url(",
        "@import",
        "xlink:href",
        "xmlns:xlink",
    ] {
        if lower.contains(forbidden) {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    let bytes = lower.as_bytes();
    let mut i = 0usize;
    let mut tag_count = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == b'>') else {
                return Err(ErrorCode::InvalidArgument);
            };
            let inner = lower[i + 1..i + 1 + rel_end].trim();
            if inner.is_empty() || inner.contains('<') {
                return Err(ErrorCode::InvalidArgument);
            }
            let is_closing = inner.starts_with('/');
            let body = inner.trim_start_matches('/').trim_end_matches('/').trim();
            let tag_end = body
                .find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(body.len());
            let tag_name = &body[..tag_end];
            if !ALLOWED_SVG_TAGS.contains(&tag_name) {
                return Err(ErrorCode::InvalidArgument);
            }
            tag_count += 1;
            if tag_count > 128 {
                return Err(ErrorCode::QuotaExceeded);
            }
            if !is_closing && tag_end < body.len() {
                let attrs = &body[tag_end..];
                for part in attrs.split('=') {
                    let attr = part
                        .split_ascii_whitespace()
                        .next_back()
                        .unwrap_or("")
                        .trim();
                    if attr.starts_with("on")
                        || matches!(
                            attr,
                            "href" | "style" | "filter" | "clip-path" | "mask" | "src"
                        )
                    {
                        return Err(ErrorCode::InvalidArgument);
                    }
                }
            }
            i = i + 1 + rel_end + 1;
        } else {
            i += 1;
        }
    }
    if tag_count < 2 {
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
    ]
    .into_iter()
    .flatten()
    {
        finite(metric.into(), 0., 512.)?;
    }
    if let Some(bw) = value.border_width {
        finite(bw.into(), 0., 3.)?;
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

fn validate_layout_items(
    items: &[LayoutItem],
    depth: usize,
    total: &mut usize,
) -> Result<(), ErrorCode> {
    if depth > 4 {
        return Err(ErrorCode::InvalidArgument);
    }
    if items.len() > 48 {
        return Err(ErrorCode::QuotaExceeded);
    }
    for item in items {
        *total += 1;
        if *total > 128 {
            return Err(ErrorCode::QuotaExceeded);
        }
        match item {
            LayoutItem::ActionButton {
                action,
                alt_action,
                icon,
                label,
                ..
            } => {
                identifier(action)?;
                if let Some(alt) = alt_action {
                    identifier(alt)?;
                }
                if let Some(ic) = icon {
                    identifier(ic)?;
                }
                if let Some(lbl) = label {
                    text(lbl, 64)?;
                }
            }
            LayoutItem::Group { items, .. } => {
                validate_layout_items(items, depth + 1, total)?;
            }
            LayoutItem::Control { .. }
            | LayoutItem::Spacer
            | LayoutItem::Separator
            | LayoutItem::PluginStatusSlot
            | LayoutItem::PluginToolbarSlot => {}
        }
    }
    Ok(())
}

fn validate_bar_spec(bar: &BarSpec, total: &mut usize) -> Result<(), ErrorCode> {
    if bar.rows.len() > 2 {
        return Err(ErrorCode::QuotaExceeded);
    }
    if let Some(max_w) = bar.floating_max_width {
        finite(max_w.into(), 320., 2400.)?;
    }
    for row in &bar.rows {
        validate_layout_items(row, 0, total)?;
    }
    Ok(())
}

pub(crate) fn shell_layout(layout: &ShellLayoutSpec) -> Result<(), ErrorCode> {
    let mut total = 0usize;
    for bar in [
        &layout.titlebar,
        &layout.dock_video,
        &layout.dock_audio,
        &layout.dock_photo,
        &layout.dock_fullscreen,
    ]
    .into_iter()
    .flatten()
    {
        validate_bar_spec(bar, &mut total)?;
    }
    if let Some(tabs) = &layout.sidebar_tabs {
        if tabs.len() > 4 {
            return Err(ErrorCode::QuotaExceeded);
        }
        let mut seen = BTreeSet::new();
        for tab in tabs {
            if !seen.insert(*tab) {
                return Err(ErrorCode::InvalidArgument);
            }
        }
    }
    Ok(())
}
pub(crate) fn widgets(values: &[Widget]) -> Result<(), ErrorCode> {
    if values.len() > 256 {
        return Err(ErrorCode::QuotaExceeded);
    }
    let mut ids = BTreeSet::new();
    let mut count = values.len();
    for widget in values {
        // The transport cap also bounds total strings/QR data. Per-field bounds
        // keep a single widget from monopolizing layout and text shaping.
        let fields = serde_json::to_value(widget).map_err(|_| ErrorCode::InvalidArgument)?;
        for (_, field) in fields.as_object().ok_or(ErrorCode::Internal)? {
            if let Some(value) = field.as_str() {
                text(value, 4096)?;
            }
        }
        let id = match widget {
            Widget::Slider { id, .. }
            | Widget::Input { id, .. }
            | Widget::Toggle { id, .. }
            | Widget::Select { id, .. }
            | Widget::ListItem { id, .. } => Some(id),
            _ => None,
        };
        if let Some(id) = id {
            identifier(id)?;
            if !ids.insert(id) {
                return Err(ErrorCode::InvalidArgument);
            }
        }
        match widget {
            Widget::Progress { ratio, .. } => finite((*ratio).into(), 0., 1.)?,
            Widget::Slider {
                value,
                min,
                max,
                step,
                action_id,
                ..
            } => {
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
                action_id, icon, ..
            } => {
                identifier(action_id)?;
                if let Some(icon) = icon {
                    identifier(icon)?;
                }
            }
            Widget::ListItem {
                action_id,
                thumbnail,
                ..
            } => {
                identifier(action_id)?;
                if let Some(resource) = thumbnail {
                    super::remote(resource)?;
                }
            }
            Widget::Input { action_id, .. }
            | Widget::Toggle { action_id, .. }
            | Widget::Select { action_id, .. } => {
                if let Some(id) = action_id {
                    identifier(id)?;
                }
            }
            Widget::ButtonGroup { buttons } => {
                count += buttons.len();
                for button in buttons {
                    text(&button.label, 256)?;
                    identifier(&button.action_id)?;
                    if let Some(icon) = &button.icon {
                        identifier(icon)?;
                    }
                }
            }
            Widget::PixelGrid { rows, .. } => {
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
            Widget::Link { url, .. } => {
                crate::url_resolver::normalize_url(url, crate::url_resolver::TransportKind::Http)?;
            }
            _ => {}
        }
        if let Widget::Select {
            selected, options, ..
        } = widget
        {
            count += options.len();
            let mut keys = BTreeSet::new();
            for option in options {
                text(&option.label, 256)?;
                text(&option.value, 1024)?;
                if !keys.insert(&option.value) {
                    return Err(ErrorCode::InvalidArgument);
                }
            }
            if !keys.contains(selected) {
                return Err(ErrorCode::InvalidArgument);
            }
        }
        if count > 256 {
            return Err(ErrorCode::QuotaExceeded);
        }
    }
    Ok(())
}
fn numbers(values: &[f32], min: f64, max: f64) -> Result<(), ErrorCode> {
    for value in values {
        finite((*value).into(), min, max)?;
    }
    Ok(())
}
pub(crate) fn overlay(nodes: &[OverlayNode], interactive: bool) -> Result<(), ErrorCode> {
    overlay_with_limit(nodes, interactive, 512)
}
pub(crate) fn overlay_with_limit(
    nodes: &[OverlayNode],
    interactive: bool,
    limit: usize,
) -> Result<(), ErrorCode> {
    if nodes.len() > 64 {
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
                numbers(&[*border_width, *radius], 0., 64.)?;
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
                numbers(&[*width], 0., 16.)?;
                1
            }
            Grid {
                cols,
                rows,
                opacity,
                ..
            } => {
                if !(2..=16).contains(cols) || !(2..=16).contains(rows) {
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
                numbers(&[*x, *y, *size, *opacity], 0., 1.)?;
                2
            }
            Text {
                x,
                y,
                text: value,
                size,
                opacity,
                ..
            } => {
                numbers(&[*x, *y, *opacity], 0., 1.)?;
                numbers(&[*size], 9., 64.)?;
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
                ..
            } => {
                numbers(&[*x, *y, *w, *h, *opacity], 0., 1.)?;
                numbers(values, 0., 1.)?;
                if values.len() > 128 {
                    return Err(ErrorCode::QuotaExceeded);
                }
                values.len() + 1
            }
            Button {
                id,
                x,
                y,
                label,
                icon,
                action_id,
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
}
