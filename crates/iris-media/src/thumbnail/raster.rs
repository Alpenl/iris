//! Area sampling in source coordinates. Keep the original EXIF transform
//! until after reduction, when the existing orientation pass is inexpensive.
use std::borrow::Cow;

pub const EDGE: usize = 160;

pub fn tile_size((width, height): (u32, u32)) -> (u32, u32) {
    let longest = width.max(height) as usize;
    if longest <= EDGE {
        return (width, height);
    }
    let scale = |v: u32| ((v as usize * EDGE + longest / 2) / longest).max(1) as u32;
    (scale(width), scale(height))
}

pub fn reduce(
    (width, height): (u32, u32),
    raw: Vec<u8>,
    cancelled: impl Fn() -> bool,
) -> Option<((u32, u32), Vec<u8>)> {
    let size = tile_size((width, height));
    if size == (width, height) {
        channels((width, height), &raw)?;
        return (!cancelled()).then_some(((width, height), raw));
    }
    resample((width, height), &raw, size, cancelled).map(|raw| (size, raw))
}

fn channels((width, height): (u32, u32), raw: &[u8]) -> Option<usize> {
    let pixels = (width as usize).checked_mul(height as usize)?;
    let ch = raw.len().checked_div(pixels)?;
    ((1..=4).contains(&ch) && pixels * ch == raw.len()).then_some(ch)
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
    let dw_u64 = dw as u64;
    (0..dw)
        .map(|x| {
            let (x0, x1) = (x * w, (x + 1) * w);
            let (sx0, sx1) = (x0 / dw, x1.div_ceil(dw));
            let (mid_start, mid_end, last, w_first, w_last) = if sx0 + 1 == sx1 {
                let w0 = (((sx0 + 1) * dw).min(x1) - (sx0 * dw).max(x0)) as u64;
                let (ms, wf) = if w0 == dw_u64 { (sx0, 0) } else { (sx1, w0) };
                (ms, sx1, None, wf, 0)
            } else {
                let (wf, wl) = (((sx0 + 1) * dw - x0) as u64, (x1 - (sx1 - 1) * dw) as u64);
                let (ms, wf) = if wf == dw_u64 {
                    (sx0, 0)
                } else {
                    (sx0 + 1, wf)
                };
                let (me, last, wl) = if wl == dw_u64 {
                    (sx1, None, 0)
                } else {
                    (sx1 - 1, Some(sx1 - 1), wl)
                };
                (ms, me, last, wf, wl)
            };
            Span {
                first: sx0,
                mid_start,
                mid_end,
                last,
                w_first,
                w_last,
            }
        })
        .collect()
}

/// Exact `floor((x + area / 2) / area)` for `x <= 255 * area` via `64×64→128` multiply-shift.
struct AreaDiv {
    area: u64,
    half: u64,
    recip: u64,
    extra_shift: u32,
}

impl AreaDiv {
    fn new(area: u64) -> Self {
        let (recip, extra_shift) = if (2..=(1 << 40)).contains(&area) {
            let shift = (2 * (64 - area.leading_zeros()) + 8).max(64);
            (
                ((1_u128 << shift).div_ceil(u128::from(area))) as u64,
                shift - 64,
            )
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
            (((u128::from(num) * u128::from(self.recip)) >> 64) as u64 >> self.extra_shift) as u8
        } else {
            (num / self.area) as u8
        }
    }
}

#[inline(always)]
fn reduce_spans<const N: usize, P: Copy>(
    row: &[P],
    spans: &[Span],
    dw: u64,
    hrow: &mut [[u64; N]],
    sample: impl Fn(P) -> [u32; N],
) {
    for (span, dst) in spans.iter().zip(hrow) {
        let mut acc = [0_u64; N];
        if span.w_first != 0 {
            let s = sample(row[span.first]);
            for c in 0..N {
                acc[c] = u64::from(s[c]) * span.w_first;
            }
        }
        let mid = &row[span.mid_start..span.mid_end];
        let mut add_slice = |slice: &[P]| {
            let mut sum = [0_u32; N];
            for &px in slice {
                let s = sample(px);
                for c in 0..N {
                    sum[c] += s[c];
                }
            }
            for c in 0..N {
                acc[c] += u64::from(sum[c]) * dw;
            }
        };
        if mid.len() <= 32_768 {
            if !mid.is_empty() {
                add_slice(mid);
            }
        } else {
            for chunk in mid.chunks(32_768) {
                add_slice(chunk);
            }
        }
        if let Some(last) = span.last {
            let s = sample(row[last]);
            for c in 0..N {
                acc[c] += u64::from(s[c]) * span.w_last;
            }
        }
        *dst = acc;
    }
}

#[inline(always)]
fn resample_channels<'a, const N: usize>(
    (h, dw, dh): (usize, usize, usize),
    spans: &[Span],
    mut out: Vec<u8>,
    cancelled: &impl Fn() -> bool,
    mut read: impl FnMut(usize, &mut Cow<'a, [u8]>) -> Option<()>,
    reduce_row: impl Fn(&[u8], &[Span], &mut [[u64; N]]),
    emit_pixel: impl Fn([u64; N]) -> [u8; 4],
) -> Option<Vec<u8>> {
    let (mut line, mut hrow, mut cached_sy) = (vec![[0_u64; N]; dw], vec![[0_u64; N]; dw], None);
    // Already-decoded sources lend a slice. Packed sources reuse one
    // expanded row, even when a span crosses two destination rows.
    let mut scan = Cow::Borrowed(&[][..]);
    for y in 0..dh {
        line.fill([0; N]);
        let (y0, y1) = (y * h, (y + 1) * h);
        for sy in y0 / dh..y1.div_ceil(dh) {
            if cancelled() {
                return None;
            }
            let wy = (((sy + 1) * dh).min(y1) - (sy * dh).max(y0)) as u64;
            if cached_sy != Some(sy) {
                read(sy, &mut scan)?;
                reduce_row(&scan, spans, &mut hrow);
                cached_sy = Some(sy);
            }
            for (acc, row) in line.iter_mut().zip(&hrow) {
                for c in 0..N {
                    acc[c] += wy * row[c];
                }
            }
        }
        out.extend(line.iter().copied().flat_map(&emit_pixel));
    }
    Some(out)
}

/// Average the source area of each output pixel. Returns straight RGBA.
pub fn resample(
    (width, height): (u32, u32),
    raw: &[u8],
    target: (u32, u32),
    cancelled: impl Fn() -> bool,
) -> Option<Vec<u8>> {
    let ch = channels((width, height), raw)?;
    let stride = width as usize * ch;
    sample((width, height), target, ch, cancelled, |sy, scan| {
        *scan = Cow::Borrowed(&raw[sy * stride..(sy + 1) * stride]);
        Some(())
    })
}

pub fn sample_rgba_rows(
    size: (u32, u32),
    target: (u32, u32),
    cancelled: impl Fn() -> bool,
    mut unpack: impl FnMut(usize, &mut [[u8; 4]]) -> Option<()>,
) -> Option<Vec<u8>> {
    sample(size, target, 4, cancelled, |sy, scan| {
        let row = scan.to_mut();
        row.resize(size.0 as usize * 4, 0);
        unpack(sy, row.as_chunks_mut::<4>().0)
    })
}

fn sample<'a>(
    (width, height): (u32, u32),
    (to_width, to_height): (u32, u32),
    ch: usize,
    cancelled: impl Fn() -> bool,
    read: impl FnMut(usize, &mut Cow<'a, [u8]>) -> Option<()>,
) -> Option<Vec<u8>> {
    let (w, h, dw, dh) = (
        width as usize,
        height as usize,
        to_width as usize,
        to_height as usize,
    );
    if dw == 0 || dh == 0 || cancelled() {
        return None;
    }
    w.checked_mul(dw)?;
    h.checked_mul(dh)?;
    let mut out = Vec::new();
    out.try_reserve_exact(dw.checked_mul(dh)?.checked_mul(4)?)
        .ok()?;
    let area = (w * h) as u64;
    let (div, opaque_a) = (AreaDiv::new(area), area.saturating_mul(255));
    let opaque_div = AreaDiv::new(opaque_a);
    let unpremul = |c: u64, a: u64| {
        if a == opaque_a {
            opaque_div.round_u8(c)
        } else {
            (c + a / 2).checked_div(a).unwrap_or(0) as u8
        }
    };
    let (dw_u64, spans) = (dw as u64, horizontal_spans(w, dw));

    match ch {
        1 => resample_channels::<1>(
            (h, dw, dh),
            &spans,
            out,
            &cancelled,
            read,
            |row, s, hrow| reduce_spans(row, s, dw_u64, hrow, |v| [u32::from(v)]),
            |[v]| {
                let g = div.round_u8(v);
                [g, g, g, 255]
            },
        ),
        2 => resample_channels::<2>(
            (h, dw, dh),
            &spans,
            out,
            &cancelled,
            read,
            |row, s, hrow| {
                let row = row.as_chunks::<2>().0;
                reduce_spans(row, s, dw_u64, hrow, |[v, a]| {
                    [u32::from(a) * u32::from(v), u32::from(a)]
                })
            },
            |[v, a]| {
                let g = unpremul(v, a);
                [g, g, g, div.round_u8(a)]
            },
        ),
        3 => resample_channels::<3>(
            (h, dw, dh),
            &spans,
            out,
            &cancelled,
            read,
            |row, s, hrow| {
                let row = row.as_chunks::<3>().0;
                reduce_spans(row, s, dw_u64, hrow, |rgb| rgb.map(u32::from))
            },
            |[r, g, b]| [div.round_u8(r), div.round_u8(g), div.round_u8(b), 255],
        ),
        4 => resample_channels::<4>(
            (h, dw, dh),
            &spans,
            out,
            &cancelled,
            read,
            |row, s, hrow| {
                let row = row.as_chunks::<4>().0;
                reduce_spans(row, s, dw_u64, hrow, |[r, g, b, a]| {
                    let a = u32::from(a);
                    [a * u32::from(r), a * u32::from(g), a * u32::from(b), a]
                })
            },
            |[r, g, b, a]| {
                [
                    unpremul(r, a),
                    unpremul(g, a),
                    unpremul(b, a),
                    div.round_u8(a),
                ]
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
    fn unpacked_rows_are_reused_and_only_read_once_at_fractional_boundaries() {
        let mut next = 0;
        let mut address = None;
        let pixels = sample_rgba_rows(
            (321, 51),
            (160, 25),
            || false,
            |y, row| {
                assert_eq!(y, next);
                next += 1;
                assert_eq!(row.len(), 321);
                assert_eq!(*address.get_or_insert(row.as_ptr()), row.as_ptr());
                row.fill([21, 53, 87, 178]);
                Some(())
            },
        );
        assert_eq!(next, 51);
        assert_eq!(pixels.unwrap(), [21, 53, 87, 178].repeat(160 * 25));
        assert!(
            sample_rgba_rows(
                (321, 51),
                (160, 25),
                || false,
                |y, _| (y < 50).then_some(())
            )
            .is_none()
        );
    }

    #[test]
    fn transparent_blue_does_not_contaminate_adjacent_red() {
        let pair = [255, 0, 0, 255, 0, 0, 255, 0];
        let (size, bytes) = reduce((320, 2), pair.repeat(320), || false).unwrap();
        assert_eq!((size, bytes), ((160, 1), [255, 0, 0, 128].repeat(160)));
    }

    #[test]
    fn fractional_edges_preserve_constant_gray_and_a_single_bright_column() {
        let (size, bytes) = reduce((623, 377), [51, 136].repeat(623 * 377), || false).unwrap();
        assert_eq!(
            (size, bytes),
            ((160, 97), [51, 51, 51, 136].repeat(160 * 97))
        );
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
        assert_eq!((size, data), ((1, 160), [0, 90, 128, 255].repeat(160)));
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
        assert_eq!((result, checks.get()), (None, 4));
    }

    #[test]
    fn fast_resample_matches_reference_bit_for_bit_across_all_channels_and_scales() {
        fn reference((w, h): (usize, usize), raw: &[u8], (dw, dh): (usize, usize)) -> Vec<u8> {
            let (ch, area) = (raw.len() / (w * h), (w * h) as u64);
            let (mut out, mut line) = (Vec::with_capacity(dw * dh * 4), vec![[0_u64; 4]; dw]);
            for y in 0..dh {
                line.fill([0; 4]);
                let (y0, y1) = (y * h, (y + 1) * h);
                for sy in y0 / dh..y1.div_ceil(dh) {
                    let wy = ((sy + 1) * dh).min(y1) - (sy * dh).max(y0);
                    let bytes = &raw[sy * w * ch..(sy + 1) * w * ch];
                    for (x, sum) in line.iter_mut().enumerate() {
                        let (x0, x1) = (x * w, (x + 1) * w);
                        for sx in x0 / dw..x1.div_ceil(dw) {
                            let wx = ((sx + 1) * dw).min(x1) - (sx * dw).max(x0);
                            let [r, g, b, a] = match bytes[sx * ch..(sx + 1) * ch] {
                                [v] => [v, v, v, 255],
                                [v, a] => [v, v, v, a],
                                [r, g, b] => [r, g, b, 255],
                                [r, g, b, a] => [r, g, b, a],
                                _ => unreachable!(),
                            };
                            let weight = (wx * wy) as u64 * u64::from(a);
                            for (dst, c) in sum.iter_mut().take(3).zip([r, g, b]) {
                                *dst += weight * u64::from(c);
                            }
                            sum[3] += weight;
                        }
                    }
                }
                for &[r, g, b, a] in &line {
                    let color = |t: u64| ((t + a / 2) / a.max(1)) as u8;
                    out.extend([color(r), color(g), color(b), ((a + area / 2) / area) as u8]);
                }
            }
            out
        }

        for ch in 1..=4 {
            for (src, dst) in [
                ((17, 13), (5, 4)),
                ((37, 29), (19, 17)),
                ((64, 48), (16, 12)),
                ((5, 7), (11, 13)),
                ((1, 9), (1, 3)),
            ] {
                let raw: Vec<u8> = (0..src.0 * src.1 * ch)
                    .map(|i| ((i * 73 + 19) % 256) as u8)
                    .collect();
                let got = resample(
                    (src.0 as u32, src.1 as u32),
                    &raw,
                    (dst.0 as u32, dst.1 as u32),
                    || false,
                )
                .unwrap();
                assert_eq!(got, reference(src, &raw, dst));
            }
        }
        for bad in [(0, 4), (4, 0), (u32::MAX, u32::MAX)] {
            assert_eq!(resample((4, 4), &[0; 16], bad, || false), None);
        }
    }
}
