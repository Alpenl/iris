//! Rebuild the Windows resource with `cargo run --locked -p iris --example windows-icon`.
//! Append `-- --check` to compare the compiled ICO without replacing it.

use std::{path::Path, sync::Arc};

use anyhow::{Context, Result, ensure};
use gpui::{DevicePixels, ParsedSvg, SvgRenderer, SvgSize, size};
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

const SIZES: &[usize] = &[16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 128, 256];

fn rasterize(renderer: &SvgRenderer, svg: &ParsedSvg, dim: usize) -> Result<Vec<u8>> {
    const SCALE: usize = 4;
    let side = DevicePixels((dim * SCALE) as i32);
    let image = renderer.render_parsed(svg, SvgSize::ExactSize(size(side, side)))?;
    let pixels = image.as_bytes(0).context("missing SVG raster")?;
    ensure!(
        pixels.len() == dim * dim * SCALE * SCALE * 4,
        "unexpected SVG dimensions"
    );
    let mut output = Vec::with_capacity(dim * dim * 4);
    // GPUI returns straight BGRA. Average each supersampled block with alpha
    // weights so transparent pixels cannot darken the silhouette.
    for rows in pixels.as_chunks::<4>().0.chunks_exact(dim * SCALE * SCALE) {
        for x in 0..dim {
            let mut sums = [0u32; 3];
            let mut alpha = 0;
            for row in rows.chunks_exact(dim * SCALE) {
                for pixel in &row[x * SCALE..(x + 1) * SCALE] {
                    let a = u32::from(pixel[3]);
                    alpha += a;
                    for (sum, channel) in sums.iter_mut().zip(pixel) {
                        *sum += u32::from(*channel) * a;
                    }
                }
            }
            let samples = (SCALE * SCALE) as u32;
            let a = ((alpha + samples / 2) / samples) as u8;
            if a == 0 {
                output.extend([0; 4]);
            } else {
                output.extend(sums.map(|sum| ((sum + alpha / 2) / alpha) as u8));
                output.push(a);
            }
        }
    }
    Ok(output)
}

fn encode_frame(dim: usize, mut bgra: Vec<u8>) -> Result<Vec<u8>> {
    let mut frame = Vec::new();
    if dim == 256 {
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        PngEncoder::new(&mut frame).write_image(&bgra, 256, 256, ExtendedColorType::Rgba8)?;
        return Ok(frame);
    }

    // Smaller shell icons are bottom-up, 32-bit DIBs with a DWORD-aligned AND mask.
    let width = dim as u32;
    for field in [
        40,
        width,
        2 * width,
        1 | (32 << 16),
        0,
        width * width * 4,
        0,
        0,
        0,
        0,
    ] {
        frame.extend(field.to_le_bytes());
    }
    let stride = dim.div_ceil(32) * 4;
    let mut mask = vec![0u8; stride * dim];
    for (y, row) in bgra.chunks_exact(dim * 4).rev().enumerate() {
        frame.extend_from_slice(row);
        for (x, pixel) in row.as_chunks::<4>().0.iter().enumerate() {
            if pixel[3] == 0 {
                mask[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    frame.extend(mask);
    Ok(frame)
}

fn main() -> Result<()> {
    let check = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [flag] if flag == "--check" => true,
        _ => anyhow::bail!("usage: windows-icon [--check]"),
    };
    let renderer = SvgRenderer::new(Arc::new(()));
    let small = renderer.parse_svg(include_bytes!(
        "../../../Resources/AppIcon-windows-small.svg"
    ))?;
    let large = renderer.parse_svg(include_bytes!("../../../Resources/AppIcon-windows.svg"))?;
    let mut ico = vec![0, 0, 1, 0];
    ico.extend((SIZES.len() as u16).to_le_bytes());
    let mut frames = Vec::new();
    for &dim in SIZES {
        let svg = if dim <= 32 { &small } else { &large };
        let frame = encode_frame(dim, rasterize(&renderer, svg, dim)?)?;
        let offset = 6 + SIZES.len() * 16 + frames.len();
        // A zero dimension in ICONDIRENTRY denotes the 256px layer.
        ico.extend([dim as u8, dim as u8, 0, 0, 1, 0, 32, 0]);
        ico.extend((frame.len() as u32).to_le_bytes());
        ico.extend((offset as u32).to_le_bytes());
        frames.extend(frame);
    }
    ico.extend(frames);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("app.ico");
    if check {
        ensure!(
            std::fs::read(path)? == ico,
            "app.ico differs from the SVG masters"
        );
    } else {
        std::fs::write(path, ico)?;
    }
    Ok(())
}
