use super::{finite, identifier, single_line, text};
use iris_api::v2::ErrorCode;
use iris_api::{
    ButtonSpec, Color, FieldCondition, OverlayNode, SidebarSection, UiThemeSpec, Widget,
};
use std::collections::BTreeSet;

const MAX_THEME_ICONS: usize = 128;
const MAX_WIDGET_COUNT: usize = 512;
const MAX_WIDGET_DEPTH: usize = 4;

/// Validates that an inline SVG icon uses strictly the canonical safe static vector subset
/// defined by [`iris_api::svg::validate_safe_svg_str`].
pub(crate) fn validate_safe_svg(svg: &str) -> Result<(), ErrorCode> {
    iris_api::svg::validate_safe_svg_str(svg).map_err(|reason| {
        if reason.contains("128 tags") {
            ErrorCode::QuotaExceeded
        } else {
            ErrorCode::InvalidArgument
        }
    })
}

pub(crate) fn theme(value: &UiThemeSpec) -> Result<(), ErrorCode> {
    if let Some(name) = &value.name {
        text(name, 128)?;
    }
    for font in [&value.ui_font, &value.mono_font].into_iter().flatten() {
        single_line(font, 128)?;
    }
    if value.icons.len() > MAX_THEME_ICONS {
        return Err(ErrorCode::QuotaExceeded);
    }
    iris_api::validate_theme_spec(value).map_err(|reason| {
        if reason.contains("128 tags") {
            ErrorCode::QuotaExceeded
        } else {
            ErrorCode::InvalidArgument
        }
    })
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

#[derive(Clone, Copy, PartialEq)]
enum Surface {
    Modal,
    Sidebar,
    Panel,
}

struct WidgetValidator<'a> {
    surface: Surface,
    fill: bool,
    collection_allowed: bool,
    has_collection: bool,
    ids: BTreeSet<&'a str>,
    count: usize,
}

impl<'a> WidgetValidator<'a> {
    fn new(surface: Surface) -> Self {
        Self {
            surface,
            fill: false,
            collection_allowed: false,
            has_collection: false,
            ids: BTreeSet::new(),
            count: 0,
        }
    }

    fn claim_id(&mut self, id: &'a str) -> Result<(), ErrorCode> {
        identifier(id)?;
        if !self.ids.insert(id) {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(())
    }

    fn validate_slice(&mut self, values: &'a [Widget], depth: usize) -> Result<(), ErrorCode> {
        if depth > MAX_WIDGET_DEPTH {
            return Err(ErrorCode::InvalidArgument);
        }
        self.count = self.count.saturating_add(values.len());
        if self.count > MAX_WIDGET_COUNT {
            return Err(ErrorCode::QuotaExceeded);
        }
        for widget in values {
            // Validate every widget field directly without allocating intermediate JSON values.
            match widget {
                // Content actions are addressed to a sidebar, modal or row.
                // Dock panels edit through host-owned documents and put rich
                // text in the rows of a collection.
                Widget::RichText { .. } | Widget::TextArea { .. }
                    if self.surface == Surface::Panel =>
                {
                    return Err(ErrorCode::InvalidArgument);
                }
                Widget::RichText {
                    id,
                    max_lines,
                    expandable,
                    ..
                } => {
                    // Body admission and Markdown expansion share a per-reply
                    // budget in prepare_content. Shape validation is independent
                    // so rejecting a document cannot hide a malformed control.
                    self.claim_id(id)?;
                    if max_lines.is_some_and(|n| !(1..=512).contains(&n))
                        || *expandable && max_lines.is_none()
                    {
                        return Err(ErrorCode::InvalidArgument);
                    }
                }
                Widget::Collection {
                    id,
                    data_key,
                    follow,
                    ..
                } => {
                    if !self.collection_allowed || self.has_collection || self.fill || depth != 0 {
                        return Err(ErrorCode::InvalidArgument);
                    }
                    self.has_collection = true;
                    self.claim_id(id)?;
                    identifier(data_key)?;
                    follow.as_deref().map_or(Ok(()), identifier)?;
                }
                Widget::TextArea {
                    id,
                    draft_key,
                    initial,
                    placeholder,
                    min_rows,
                    max_rows,
                    max_chars,
                    submit_action,
                    attachments,
                    ..
                } => {
                    if let Some(destination) = attachments {
                        let url = crate::url_resolver::normalize_url(
                            destination,
                            crate::url_resolver::TransportKind::Http,
                        )?;
                        if url.scheme() != "https" {
                            return Err(ErrorCode::Denied);
                        }
                    }
                    self.claim_id(id)?;
                    identifier(draft_key)?;
                    identifier(submit_action)?;
                    text(initial, 32768)?;
                    single_line(placeholder, 512)?;
                    if *min_rows == 0
                        || max_rows < min_rows
                        || *max_rows > 24
                        || !(1..=32768).contains(max_chars)
                    {
                        return Err(ErrorCode::InvalidArgument);
                    }
                }
                Widget::Label { .. }
                | Widget::Stat { .. }
                | Widget::Progress { .. }
                | Widget::Badge { .. }
                | Widget::Divider => validate_display_widget(widget)?,
                Widget::Document {
                    id,
                    label,
                    placeholder,
                    height,
                    content,
                    markdown,
                    visible_when,
                } => {
                    use iris_api::{TextAreaContent as Content, TextAreaHeight as Height};
                    if let Some(md) = markdown
                        && (matches!(content, Content::Form { .. })
                            || ((md.video_frame || md.subtitle_cue || md.transcription)
                                && (!matches!(content, Content::Editor { .. })
                                    || self.surface != Surface::Panel
                                    || !md.time_links)))
                    {
                        return Err(ErrorCode::InvalidArgument);
                    }
                    self.claim_id(id)?;
                    single_line(label, 256)?;
                    if label.trim().is_empty() {
                        return Err(ErrorCode::InvalidArgument);
                    }
                    if let Some(hint) = placeholder {
                        text(hint, 1024)?;
                    }
                    match height {
                        Height::Rows { count: 2..=30 } => {}
                        Height::Fill
                            if self.surface == Surface::Panel
                                && depth == 0
                                && !self.fill
                                && !self.has_collection =>
                        {
                            self.fill = true
                        }
                        _ => return Err(ErrorCode::InvalidArgument),
                    }
                    match content {
                        Content::Form { value } if self.surface == Surface::Modal => {
                            text(value, iris_api::TEXT_FORM_BYTES)?;
                            validate_field_condition(visible_when.as_ref())?;
                        }
                        Content::Editor { document_id, .. }
                        | Content::ReadOnly { document_id, .. }
                            if self.surface != Surface::Modal && visible_when.is_none() =>
                        {
                            identifier(document_id)?
                        }
                        _ => return Err(ErrorCode::InvalidArgument),
                    }
                }
                Widget::Slider { .. }
                | Widget::Input { .. }
                | Widget::Toggle { .. }
                | Widget::Select { .. } => self.validate_input_widget(widget)?,
                Widget::Button { .. } | Widget::ButtonGroup { .. } | Widget::ListItem { .. } => {
                    self.validate_action_widget(widget)?
                }
                Widget::PixelGrid { .. } | Widget::Link { .. } | Widget::Image { .. } => {
                    validate_rich_widget(widget)?
                }
                Widget::Row { .. } | Widget::Column { .. } | Widget::Card { .. } => {
                    self.validate_container_widget(widget, depth)?
                }
            }
            if self.count > MAX_WIDGET_COUNT {
                return Err(ErrorCode::QuotaExceeded);
            }
        }
        Ok(())
    }

    fn validate_input_widget(&mut self, widget: &'a Widget) -> Result<(), ErrorCode> {
        match widget {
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
                self.claim_id(id)?;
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
                Ok(())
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
                self.claim_id(id)?;
                if let Some(label) = label {
                    text(label, 4096)?;
                }
                text(value, 4096)?;
                text(placeholder, 4096)?;
                if let Some(action_id) = action_id {
                    identifier(action_id)?;
                }
                validate_field_condition(visible_when.as_ref())
            }
            Widget::Toggle {
                id,
                label,
                checked: _,
                action_id,
                visible_when,
            } => {
                self.claim_id(id)?;
                text(label, 4096)?;
                if let Some(action_id) = action_id {
                    identifier(action_id)?;
                }
                validate_field_condition(visible_when.as_ref())
            }
            Widget::Select {
                id,
                label,
                selected,
                options,
                action_id,
                visible_when,
            } => {
                self.claim_id(id)?;
                if let Some(label) = label {
                    text(label, 4096)?;
                }
                text(selected, 4096)?;
                if let Some(action_id) = action_id {
                    identifier(action_id)?;
                }
                self.count = self.count.saturating_add(options.len());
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
                validate_field_condition(visible_when.as_ref())
            }
            _ => unreachable!("validate_input_widget called with non-input widget"),
        }
    }

    fn validate_action_widget(&mut self, widget: &'a Widget) -> Result<(), ErrorCode> {
        match widget {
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
                Ok(())
            }
            Widget::ButtonGroup { buttons } => {
                self.count = self.count.saturating_add(buttons.len());
                for button in buttons {
                    validate_button_spec(button)?;
                }
                Ok(())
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
                self.claim_id(id)?;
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
                    self.count = self.count.saturating_add(1);
                    validate_button_spec(secondary)?;
                }
                Ok(())
            }
            _ => unreachable!("validate_action_widget called with non-action widget"),
        }
    }

    fn validate_container_widget(
        &mut self,
        widget: &'a Widget,
        depth: usize,
    ) -> Result<(), ErrorCode> {
        match widget {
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
                self.validate_slice(children, depth + 1)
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
                self.validate_slice(children, depth + 1)
            }
            _ => unreachable!("validate_container_widget called with non-container widget"),
        }
    }
}

fn validate_display_widget(widget: &Widget) -> Result<(), ErrorCode> {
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
            validate_field_condition(visible_when.as_ref())
        }
        Widget::Stat {
            label,
            value,
            accent: _,
            color,
        } => {
            text(label, 4096)?;
            text(value, 4096)?;
            validate_opt_color(color.as_ref())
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
            Ok(())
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
            Ok(())
        }
        Widget::Divider => Ok(()),
        _ => unreachable!("validate_display_widget called with non-display widget"),
    }
}

fn validate_rich_widget(widget: &Widget) -> Result<(), ErrorCode> {
    match widget {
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
            Ok(())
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
            crate::url_resolver::normalize_url(url, crate::url_resolver::TransportKind::Http)
                .map(|_| ())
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
            Ok(())
        }
        _ => unreachable!("validate_rich_widget called with non-rich widget"),
    }
}

pub(super) fn panel(values: &[Widget]) -> Result<(), ErrorCode> {
    let mut validator = WidgetValidator::new(Surface::Panel);
    validator.collection_allowed = true;
    validator.validate_slice(values, 0)
}
pub(crate) fn widgets(values: &[Widget]) -> Result<(), ErrorCode> {
    WidgetValidator::new(Surface::Modal).validate_slice(values, 0)
}

pub(crate) fn widgets_in_sections(sections: &[SidebarSection]) -> Result<(), ErrorCode> {
    let mut validator = WidgetValidator::new(Surface::Sidebar);
    for section in sections {
        validator.collection_allowed = !section.collapsible && !section.collapsed;
        validator.validate_slice(&section.widgets, 0)?;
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
    fn a_panel_takes_one_top_level_list_and_no_filling_editor_beside_it() {
        let list = |id: &str| Widget::Collection {
            id: id.into(),
            data_key: "a".into(),
            scope: iris_api::content::ContentScope::Window,
            follow: None,
        };
        let fill: Widget = serde_json::from_value(serde_json::json!({
            "kind": "document", "id": "body", "label": "Body",
            "content": {"kind": "editor", "document_id": "a"}, "height": {"kind": "fill"}
        }))
        .unwrap();
        let rich = Widget::RichText {
            id: "text".into(),
            content: iris_api::content::TextContent::plain("text"),
            max_lines: None,
            expandable: false,
        };
        assert_eq!(super::panel(&[list("a"), Widget::Divider]), Ok(()));
        assert_eq!(super::panel(std::slice::from_ref(&fill)), Ok(()));
        for bad in [
            vec![list("a"), list("b")],
            vec![list("a"), fill.clone()],
            vec![fill, list("a")],
            vec![Widget::Column {
                children: vec![list("a")],
                gap: None,
                visible_when: None,
            }],
            vec![rich],
        ] {
            assert!(super::panel(&bad).is_err(), "{bad:?}");
        }
    }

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

#[cfg(test)]
mod panel_tests {
    use super::*;
    use iris_api::{TextAreaContent, TextAreaHeight as Height, TextDelivery, v2::Capability};
    fn area(id: &str, height: Height, content: TextAreaContent) -> Widget {
        Widget::Document {
            id: id.into(),
            height,
            content,
            markdown: None,
            label: "Label".into(),
            placeholder: None,
            visible_when: None,
        }
    }
    #[test]
    fn area_surfaces_and_recursive_grants() {
        let doc = TextAreaContent::Editor {
            document_id: "book".into(),
            media: None,
            delivery: TextDelivery::Changes,
        };
        let form = TextAreaContent::Form {
            value: "one\ntwo".into(),
        };
        assert!(widgets(&[area("id", Height::default(), form.clone())]).is_ok());
        assert!(panel(&[area("id", Height::default(), form)]).is_err());
        assert!(widgets(&[area("id", Height::default(), doc.clone())]).is_err());
        assert!(panel(&[area("id", Height::Rows { count: 1 }, doc.clone())]).is_err());
        let fill = area("a", Height::Fill, doc.clone());
        assert!(panel(std::slice::from_ref(&fill)).is_ok());
        assert!(panel(&[fill.clone(), area("b", Height::Fill, doc.clone())]).is_err());
        let nest = |w| Widget::Column {
            children: vec![w],
            gap: None,
            visible_when: None,
        };
        assert!(panel(&[nest(fill)]).is_err());
        let m: iris_api::v2::Manifest = serde_json::from_str(include_str!(
            "../../../../examples/plugins/notes/plugin.json"
        ))
        .unwrap();
        let c = iris_api::v2::HostCommand::SetDockPanel {
            mount_id: iris_api::v2::Id(1),
            revision: iris_api::v2::WireU64(1),
            widgets: vec![nest(area("a", Height::default(), doc))],
        };
        assert!(!crate::validation::valid_panel_contract(
            &c,
            &m,
            &BTreeSet::new(),
            true
        ));
        assert!(crate::validation::valid_panel_contract(
            &c,
            &m,
            &BTreeSet::from([Capability::UiTextChanges]),
            true
        ));
    }
    #[test]
    fn form_budget_counts_escaped_event() {
        let values = (0..9)
            .map(|i| (format!("v{i}"), "\n".repeat(4096)))
            .collect();
        assert!(crate::WindowSession::check_modal_submit("form", &values, None).is_err());
    }
}
