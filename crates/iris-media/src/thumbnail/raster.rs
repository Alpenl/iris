//! Area sampling in source coordinates. Keep the original EXIF transform
//! until after reduction, when the existing orientation pass is inexpensive.
pub const EDGE: usize = 160;

/// Sample a gallery tile. Input has already passed the still decoder's dimension and allocation
/// limits. Leave small images alone, including their native channel count.
pub fn reduce(
    (width, height): (u32, u32),
    raw: Vec<u8>,
    cancelled: impl Fn() -> bool,
) -> Option<((u32, u32), Vec<u8>)> {
    let longest = width.max(height) as usize;
    if longest <= EDGE {
        channels((width, height), &raw)?;
        return (!cancelled()).then_some(((width, height), raw));
    }
    let scale = |value: u32| ((value as usize * EDGE + longest / 2) / longest).max(1) as u32;
    let size = (scale(width), scale(height));
    resample((width, height), &raw, size, cancelled).map(|raw| (size, raw))
}

fn channels((width, height): (u32, u32), raw: &[u8]) -> Option<usize> {
    let pixels = (width as usize).checked_mul(height as usize)?;
    let channels = raw.len().checked_div(pixels)?;
    ((1..=4).contains(&channels) && pixels * channels == raw.len()).then_some(channels)
}

/// Average the source area of each output pixel. Returns straight RGBA.
pub fn resample(
    (width, height): (u32, u32),
    raw: &[u8],
    (to_width, to_height): (u32, u32),
    cancelled: impl Fn() -> bool,
) -> Option<Vec<u8>> {
    let channels = channels((width, height), raw)?;
    if cancelled() {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    let (dw, dh) = (to_width as usize, to_height as usize);
    let pixels = w * h;
    let mut out = Vec::new();
    out.try_reserve_exact(dw.checked_mul(dh)?.checked_mul(4)?)
        .ok()?;
    let mut line = vec![[0_u64; 4]; dw];
    let area = pixels as u64;

    // Measure each overlap exactly in units of 1/dw by 1/dh source pixels.
    // Every output pixel then has an area of w*h units. Accumulate colors
    // premultiplied, then return straight RGBA to the shared orientation pass.
    for y in 0..dh {
        line.fill([0; 4]);
        let (y0, y1) = (y * h, (y + 1) * h);
        for sy in y0 / dh..y1.div_ceil(dh) {
            if cancelled() {
                return None;
            }
            let wy = ((sy + 1) * dh).min(y1) - (sy * dh).max(y0);
            let bytes = &raw[sy * w * channels..(sy + 1) * w * channels];
            for (x, sum) in line.iter_mut().enumerate() {
                let (x0, x1) = (x * w, (x + 1) * w);
                for sx in x0 / dw..x1.div_ceil(dw) {
                    let wx = ((sx + 1) * dw).min(x1) - (sx * dw).max(x0);
                    let (r, g, b, a) = match bytes[sx * channels..(sx + 1) * channels] {
                        [v] => (v, v, v, 255),
                        [v, a] => (v, v, v, a),
                        [r, g, b] => (r, g, b, 255),
                        [r, g, b, a] => (r, g, b, a),
                        _ => return None,
                    };
                    let weight = (wx * wy) as u64 * u64::from(a);
                    sum[0] += weight * u64::from(r);
                    sum[1] += weight * u64::from(g);
                    sum[2] += weight * u64::from(b);
                    sum[3] += weight;
                }
            }
        }
        for &[r, g, b, a] in &line {
            let color = |total: u64| ((total + a / 2) / a.max(1)) as u8;
            out.extend_from_slice(&[color(r), color(g), color(b), ((a + area / 2) / area) as u8]);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn transparent_blue_does_not_contaminate_adjacent_red() {
        let pair = [255, 0, 0, 255, 0, 0, 255, 0];
        let (size, bytes) = reduce((320, 2), pair.repeat(320), || false).unwrap();
        assert_eq!(size, (160, 1));
        assert_eq!(bytes, [255, 0, 0, 128].repeat(160));
    }

    #[test]
    fn fractional_edges_preserve_constant_gray_and_a_single_bright_column() {
        let (size, bytes) = reduce((623, 377), [51, 136].repeat(623 * 377), || false).unwrap();
        assert_eq!(size, (160, 97));
        assert_eq!(bytes, [51, 51, 51, 136].repeat(160 * 97));
        let mut line = vec![0; 161];
        line[80] = 255;
        let (_, out) = reduce((161, 1), line, || false).unwrap();
        assert_eq!(
            &out[79 * 4..81 * 4],
            [127, 127, 127, 255, 127, 127, 127, 255]
        );
    }

    #[test]
    fn tall_strips_are_at_least_one_pixel_wide_and_icons_are_never_enlarged() {
        let (size, data) = reduce((1, 8192), [0, 90, 128].repeat(8192), || false).unwrap();
        assert_eq!(size, (1, 160));
        assert_eq!(data, [0, 90, 128, 255].repeat(160));
        assert_eq!(reduce((1, 1), vec![7], || false), Some(((1, 1), vec![7])));
        assert_eq!(reduce((0, 1), vec![], || false), None);
        assert_eq!(reduce((2, 2), vec![0; 7], || false), None);
    }

    #[test]
    fn cancellation_during_resampling_returns_no_partial_image() {
        let checks = Cell::new(0);
        let result = reduce((512, 321), vec![4; 512 * 321], || {
            checks.set(checks.get() + 1);
            checks.get() == 4
        });
        assert_eq!(result, None);
        assert_eq!(checks.get(), 4);
    }
}
