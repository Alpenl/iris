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

struct Span {
    first: usize,
    mid_start: usize,
    mid_end: usize,
    last: Option<usize>,
    w_first: u64,
    w_last: u64,
}

fn horizontal_spans(w: usize, dw: usize) -> Vec<Span> {
    (0..dw)
        .map(|x| {
            let (x0, x1) = (x * w, (x + 1) * w);
            let sx0 = x0 / dw;
            let sx1 = x1.div_ceil(dw);
            if sx0 + 1 == sx1 {
                Span {
                    first: sx0,
                    mid_start: sx1,
                    mid_end: sx1,
                    last: None,
                    w_first: (((sx0 + 1) * dw).min(x1) - (sx0 * dw).max(x0)) as u64,
                    w_last: 0,
                }
            } else {
                Span {
                    first: sx0,
                    mid_start: sx0 + 1,
                    mid_end: sx1 - 1,
                    last: Some(sx1 - 1),
                    w_first: ((sx0 + 1) * dw - x0) as u64,
                    w_last: (x1 - (sx1 - 1) * dw) as u64,
                }
            }
        })
        .collect()
}

/// Exact `floor((x + area / 2) / area)` for any `x <= 255 * area`, replacing
/// slow 64-bit hardware division with a single 64×64→128 high-multiply (`umulh`)
/// plus right shift when `2 <= area <= 2^30`.
struct AreaDiv {
    area: u64,
    half: u64,
    recip: u64,
    extra_shift: u32,
}

impl AreaDiv {
    const FAST_LIMIT: u64 = 1 << 30;

    fn new(area: u64) -> Self {
        let (recip, extra_shift) = if (2..=Self::FAST_LIMIT).contains(&area) {
            let k = 64 - area.leading_zeros();
            let shift = (2 * k + 8).max(64);
            let recip = (1_u128 << shift).div_ceil(u128::from(area));
            (recip as u64, shift - 64)
        } else {
            (0, 0)
        };
        Self {
            area,
            half: area / 2,
            recip,
            extra_shift,
        }
    }

    #[inline(always)]
    fn round_u8(&self, total: u64) -> u8 {
        let num = total + self.half;
        if self.recip != 0 {
            let hi = ((u128::from(num) * u128::from(self.recip)) >> 64) as u64;
            (hi >> self.extra_shift) as u8
        } else {
            (num / self.area) as u8
        }
    }
}

#[inline(always)]
fn resample_channels<const N: usize>(
    h: usize,
    (dw, dh): (usize, usize),
    spans: &[Span],
    mut out: Vec<u8>,
    cancelled: &impl Fn() -> bool,
    reduce_row: impl Fn(usize, &[Span], &mut [[u64; N]]),
    emit_row: impl Fn(&[[u64; N]], &mut Vec<u8>),
) -> Option<Vec<u8>> {
    let (mut line, mut hrow, mut cached_sy) = (vec![[0_u64; N]; dw], vec![[0_u64; N]; dw], None);
    for y in 0..dh {
        line.fill([0; N]);
        let (y0, y1) = (y * h, (y + 1) * h);
        for sy in y0 / dh..y1.div_ceil(dh) {
            if cancelled() {
                return None;
            }
            let wy = (((sy + 1) * dh).min(y1) - (sy * dh).max(y0)) as u64;
            if cached_sy != Some(sy) {
                reduce_row(sy, spans, &mut hrow);
                cached_sy = Some(sy);
            }
            for (acc, row) in line.iter_mut().zip(&hrow) {
                for c in 0..N {
                    acc[c] += wy * row[c];
                }
            }
        }
        emit_row(&line, &mut out);
    }
    Some(out)
}

/// Average the source area of each output pixel. Returns straight RGBA.
pub fn resample(
    (width, height): (u32, u32),
    raw: &[u8],
    (to_width, to_height): (u32, u32),
    cancelled: impl Fn() -> bool,
) -> Option<Vec<u8>> {
    let channels = channels((width, height), raw)?;
    let (w, h) = (width as usize, height as usize);
    let (dw, dh) = (to_width as usize, to_height as usize);
    if dw == 0 || dh == 0 || cancelled() {
        return None;
    }
    w.checked_mul(dw)?;
    h.checked_mul(dh)?;
    let mut out = Vec::new();
    out.try_reserve_exact(dw.checked_mul(dh)?.checked_mul(4)?)
        .ok()?;
    let div = AreaDiv::new((w * h) as u64);
    let dw_u64 = dw as u64;
    let spans = horizontal_spans(w, dw);

    // Measure each overlap exactly in units of 1/dw by 1/dh source pixels.
    // Every output pixel then has an area of w*h units. Accumulate colors
    // premultiplied, then return straight RGBA to the shared orientation pass.
    // Opaque inputs (1/3 channels) skip the constant alpha factor since
    // floor((255*R + floor(255*A/2)) / (255*A)) == floor((R + floor(A/2)) / A).
    match channels {
        1 => resample_channels::<1>(
            h,
            (dw, dh),
            &spans,
            out,
            &cancelled,
            |sy, spans, hrow| {
                let bytes = &raw[sy * w..(sy + 1) * w];
                for (span, dst) in spans.iter().zip(hrow) {
                    let mut s = u64::from(bytes[span.first]) * span.w_first;
                    if span.mid_start < span.mid_end {
                        let mid: u64 = bytes[span.mid_start..span.mid_end]
                            .iter()
                            .map(|&v| u64::from(v))
                            .sum();
                        s += mid * dw_u64;
                    }
                    if let Some(last) = span.last {
                        s += u64::from(bytes[last]) * span.w_last;
                    }
                    *dst = [s];
                }
            },
            |line, out| {
                for &[v] in line {
                    let g = div.round_u8(v);
                    out.extend_from_slice(&[g, g, g, 255]);
                }
            },
        ),
        2 => resample_channels::<2>(
            h,
            (dw, dh),
            &spans,
            out,
            &cancelled,
            |sy, spans, hrow| {
                let row = raw[sy * w * 2..(sy + 1) * w * 2].as_chunks::<2>().0;
                for (span, dst) in spans.iter().zip(hrow) {
                    let p = row[span.first];
                    let a0 = span.w_first * u64::from(p[1]);
                    let (mut sv, mut sa) = (a0 * u64::from(p[0]), a0);
                    if span.mid_start < span.mid_end {
                        let (mut mv, mut ma) = (0_u64, 0_u64);
                        for &[v, a] in &row[span.mid_start..span.mid_end] {
                            let a = u64::from(a);
                            mv += a * u64::from(v);
                            ma += a;
                        }
                        sv += mv * dw_u64;
                        sa += ma * dw_u64;
                    }
                    if let Some(last) = span.last {
                        let p = row[last];
                        let al = span.w_last * u64::from(p[1]);
                        sv += al * u64::from(p[0]);
                        sa += al;
                    }
                    *dst = [sv, sa];
                }
            },
            |line, out| {
                for &[v, a] in line {
                    let g = ((v + a / 2) / a.max(1)) as u8;
                    out.extend_from_slice(&[g, g, g, div.round_u8(a)]);
                }
            },
        ),
        3 => resample_channels::<3>(
            h,
            (dw, dh),
            &spans,
            out,
            &cancelled,
            |sy, spans, hrow| {
                let row = raw[sy * w * 3..(sy + 1) * w * 3].as_chunks::<3>().0;
                for (span, dst) in spans.iter().zip(hrow) {
                    let p = row[span.first];
                    let mut sr = u64::from(p[0]) * span.w_first;
                    let mut sg = u64::from(p[1]) * span.w_first;
                    let mut sb = u64::from(p[2]) * span.w_first;
                    if span.mid_start < span.mid_end {
                        // Chunk at 2^23 pixels (2^23 * 255 < 2^31) so u32 SIMD sums never overflow.
                        for chunk in row[span.mid_start..span.mid_end].chunks(1 << 23) {
                            let (mut mr, mut mg, mut mb) = (0_u32, 0_u32, 0_u32);
                            for &[r, g, b] in chunk {
                                mr += u32::from(r);
                                mg += u32::from(g);
                                mb += u32::from(b);
                            }
                            sr += u64::from(mr) * dw_u64;
                            sg += u64::from(mg) * dw_u64;
                            sb += u64::from(mb) * dw_u64;
                        }
                    }
                    if let Some(last) = span.last {
                        let p = row[last];
                        sr += u64::from(p[0]) * span.w_last;
                        sg += u64::from(p[1]) * span.w_last;
                        sb += u64::from(p[2]) * span.w_last;
                    }
                    *dst = [sr, sg, sb];
                }
            },
            |line, out| {
                for &[r, g, b] in line {
                    out.extend_from_slice(&[
                        div.round_u8(r),
                        div.round_u8(g),
                        div.round_u8(b),
                        255,
                    ]);
                }
            },
        ),
        4 => resample_channels::<4>(
            h,
            (dw, dh),
            &spans,
            out,
            &cancelled,
            |sy, spans, hrow| {
                let row = raw[sy * w * 4..(sy + 1) * w * 4].as_chunks::<4>().0;
                for (span, dst) in spans.iter().zip(hrow) {
                    let p = row[span.first];
                    let a0 = span.w_first * u64::from(p[3]);
                    let mut sr = a0 * u64::from(p[0]);
                    let mut sg = a0 * u64::from(p[1]);
                    let mut sb = a0 * u64::from(p[2]);
                    let mut sa = a0;
                    if span.mid_start < span.mid_end {
                        let (mut mr, mut mg, mut mb, mut ma) = (0_u64, 0_u64, 0_u64, 0_u64);
                        for &[r, g, b, a] in &row[span.mid_start..span.mid_end] {
                            let a = u64::from(a);
                            mr += a * u64::from(r);
                            mg += a * u64::from(g);
                            mb += a * u64::from(b);
                            ma += a;
                        }
                        sr += mr * dw_u64;
                        sg += mg * dw_u64;
                        sb += mb * dw_u64;
                        sa += ma * dw_u64;
                    }
                    if let Some(last) = span.last {
                        let p = row[last];
                        let al = span.w_last * u64::from(p[3]);
                        sr += al * u64::from(p[0]);
                        sg += al * u64::from(p[1]);
                        sb += al * u64::from(p[2]);
                        sa += al;
                    }
                    *dst = [sr, sg, sb, sa];
                }
            },
            |line, out| {
                for &[r, g, b, a] in line {
                    let denom = a.max(1);
                    let half_a = a / 2;
                    out.extend_from_slice(&[
                        ((r + half_a) / denom) as u8,
                        ((g + half_a) / denom) as u8,
                        ((b + half_a) / denom) as u8,
                        div.round_u8(a),
                    ]);
                }
            },
        ),
        _ => None,
    }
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

    #[test]
    fn fast_resample_matches_reference_bit_for_bit_across_all_channels_and_scales() {
        fn reference((w, h): (usize, usize), raw: &[u8], (dw, dh): (usize, usize)) -> Vec<u8> {
            let channels = raw.len() / (w * h);
            let area = (w * h) as u64;
            let mut out = Vec::with_capacity(dw * dh * 4);
            let mut line = vec![[0_u64; 4]; dw];
            for y in 0..dh {
                line.fill([0; 4]);
                let (y0, y1) = (y * h, (y + 1) * h);
                for sy in y0 / dh..y1.div_ceil(dh) {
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
                                _ => unreachable!(),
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
                    out.extend_from_slice(&[
                        color(r),
                        color(g),
                        color(b),
                        ((a + area / 2) / area) as u8,
                    ]);
                }
            }
            out
        }

        for channels in 1..=4 {
            for ((w, h), (dw, dh)) in [
                ((17, 13), (5, 4)),
                ((37, 29), (19, 17)),
                ((64, 48), (16, 12)),
                ((5, 7), (11, 13)),
                ((1, 9), (1, 3)),
            ] {
                let raw: Vec<u8> = (0..w * h * channels)
                    .map(|i| ((i * 73 + 19) % 256) as u8)
                    .collect();
                let got =
                    resample((w as u32, h as u32), &raw, (dw as u32, dh as u32), || false).unwrap();
                let want = reference((w, h), &raw, (dw, dh));
                assert_eq!(got, want, "ch={channels} {w}x{h}->{dw}x{dh}");
            }
        }
        assert_eq!(resample((4, 4), &[0; 16], (0, 4), || false), None);
        assert_eq!(resample((4, 4), &[0; 16], (4, 0), || false), None);
        assert_eq!(
            resample((4, 4), &[0; 16], (u32::MAX, u32::MAX), || false),
            None
        );
    }
}
