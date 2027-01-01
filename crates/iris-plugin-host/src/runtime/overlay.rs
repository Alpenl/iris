//! The v2 viewport budget counts expanded geometry, not just the number of
//! top-level commands. A static layer is passive and cannot register actions.
use iris_api::{OverlayNode, v2::ErrorCode};
use iris_base::text::has_unsafe_line_char;

fn bounded(values: &[f32], min: f32, max: f32) -> Result<(), ErrorCode> {
    values
        .iter()
        .all(|value| (min..=max).contains(value))
        .then_some(())
        .ok_or(ErrorCode::InvalidArgument)
}

fn quota(count: usize, max: usize) -> Result<(), ErrorCode> {
    (count <= max).then_some(()).ok_or(ErrorCode::QuotaExceeded)
}

pub(super) fn validate(nodes: &[OverlayNode]) -> Result<(), ErrorCode> {
    quota(nodes.len(), 256)?;
    let mut elements = 0;
    for node in nodes {
        use OverlayNode::*;
        elements += match node {
            Box {
                x,
                y,
                w,
                h,
                opacity,
                border_width,
                radius,
                ..
            } => {
                bounded(&[*x, *y, *w, *h, *opacity], 0., 1.)?;
                bounded(&[*border_width], 0., 16.)?;
                bounded(&[*radius], 0., 64.)?;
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
                bounded(&[*x1, *y1, *x2, *y2, *opacity], 0., 1.)?;
                bounded(&[*width], 0.5, 16.)?;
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
                bounded(&[*opacity], 0., 1.)?;
                usize::from(cols + rows)
            }
            Crosshair {
                x,
                y,
                size,
                opacity,
                ..
            } => {
                bounded(&[*x, *y, *opacity], 0., 1.)?;
                bounded(&[*size], 0.005, 1.)?;
                2
            }
            Text {
                x,
                y,
                text,
                size,
                opacity,
                bg_radius,
                padding,
                max_width,
                ..
            } => {
                bounded(&[*x, *y, *opacity], 0., 1.)?;
                bounded(&[*size], 8., 160.)?;
                bounded(bg_radius.as_slice(), 0., 64.)?;
                bounded(padding.as_slice(), 0., 64.)?;
                bounded(max_width.as_slice(), 0.01, 4096.)?;
                quota(text.len(), 4096)?;
                if has_unsafe_line_char(text) {
                    return Err(ErrorCode::InvalidArgument);
                }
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
                quota(values.len(), 256)?;
                bounded(&[*x, *y, *w, *h, *opacity], 0., 1.)?;
                bounded(values, 0., 1.)?;
                bounded(gap.as_slice(), 0., 32.)?;
                bounded(radius.as_slice(), 0., 32.)?;
                values.len() + 1
            }
            Polyline {
                points,
                width,
                opacity,
                ..
            } => {
                quota(points.len(), 256)?;
                for &(x, y) in points {
                    bounded(&[x, y], 0., 1.)?;
                }
                bounded(&[*width], 0.5, 16.)?;
                bounded(&[*opacity], 0., 1.)?;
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
                bounded(&[*x, *y, *r, *opacity], 0., 1.)?;
                bounded(&[*border_width], 0., 16.)?;
                1
            }
            Button { .. } => return Err(ErrorCode::Denied),
        };
        quota(elements, 2048)?;
    }
    Ok(())
}
